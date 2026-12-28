//! Providers whose refresh is not the plain OAuth form/JSON exchange (Go `proxy/oauth/*.go`).

use crate::refresher::{parse_expiry, safe_error_body, valid_region};
use chrono::{DateTime, Utc};
use busbar_auth::token_refresh::RefreshedToken;
use busbar_core::Error;
use serde_json::{Map, Value, json};
use std::time::Duration;

const MAX_BODY: usize = 1 << 20;
const TIMEOUT: Duration = Duration::from_secs(15);

fn now() -> i64 {
    Utc::now().timestamp()
}

fn expires_in(seconds: i64) -> Option<i64> {
    (seconds > 0).then(|| now().saturating_add(seconds))
}

fn provider_data(connection: &Map<String, Value>) -> Option<&Map<String, Value>> {
    connection
        .get("providerSpecificData")
        .and_then(Value::as_object)
}

/// A trimmed string member of the connection's `providerSpecificData` (Go `StringMap` + `TrimSpace`).
fn data_str<'a>(connection: &'a Map<String, Value>, key: &str) -> &'a str {
    provider_data(connection)
        .and_then(|data| data.get(key))
        .and_then(Value::as_str)
        .map_or("", str::trim)
}

fn current_access_token(connection: &Map<String, Value>) -> &str {
    connection
        .get("accessToken")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn number(value: &Value, key: &str) -> i64 {
    value.get(key).and_then(Value::as_i64).unwrap_or(0)
}

fn bad_answer(label: &str, what: &str) -> Error {
    Error::Upstream {
        status: 502,
        body: format!("{label}: {what}"),
    }
}

/// The token endpoint refused the exchange: its status with the body capped at 200 bytes and
/// stripped of the refresh token it may echo (Go `truncateBody`).
fn rejected(status: u16, body: &[u8], refresh_token: &str) -> Error {
    Error::Upstream {
        status,
        body: safe_error_body(body, &[refresh_token]),
    }
}

/// Sends `request` and reads at most 1 MiB of the answer: `(status, body)`.
async fn send(request: reqwest::RequestBuilder, label: &str) -> Result<(u16, Vec<u8>), Error> {
    let mut response = request
        .timeout(TIMEOUT)
        .send()
        .await
        .map_err(|error| Error::Transport(format!("{label}: {error}")))?;
    let status = response.status().as_u16();
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| Error::Transport(format!("{label} response: {error}")))?
    {
        let room = MAX_BODY - body.len();
        body.extend_from_slice(&chunk[..chunk.len().min(room)]);
        if body.len() >= MAX_BODY {
            break;
        }
    }
    Ok((status, body))
}

fn parse(bytes: &[u8], label: &str) -> Result<Value, Error> {
    serde_json::from_slice(bytes).map_err(|_| bad_answer(label, "parse refresh response"))
}

fn form(fields: &[(&str, &str)]) -> String {
    url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(fields.iter().copied())
        .finish()
}

fn md5_hex(input: &str) -> String {
    use md5::Digest;
    format!("{:x}", md5::Md5::digest(input.as_bytes()))
}

// ---- Agentastic (Busbar tokenRefresh/providers.js) ----

/// Supabase refresh: JSON body plus the public `apikey` header; the refresh token rotates on use.
pub(crate) async fn agentastic(
    http: &reqwest::Client,
    url: &str,
    refresh_token: &str,
) -> Result<RefreshedToken, Error> {
    let request = http
        .post(url)
        .header("Accept", "application/json")
        .header("apikey", busbar_providers::agentastic::SUPABASE_ANON_KEY)
        .json(&json!({"refresh_token": refresh_token}));
    let (status, bytes) = send(request, "agentastic refresh").await?;
    if !(200..300).contains(&status) {
        let body = String::from_utf8_lossy(&bytes).to_ascii_lowercase();
        // Only a re-login helps once the single-use grant is spent: report it as dead (401).
        let dead = ["refresh_token_already_used", "invalid_grant", "refresh_token_not_found"]
            .iter()
            .any(|code| body.contains(code));
        return Err(rejected(if dead { 401 } else { status }, &bytes, refresh_token));
    }
    let wire = parse(&bytes, "agentastic refresh")?;
    let access = text(&wire, "access_token");
    if access.is_empty() {
        return Err(bad_answer("agentastic refresh", "empty access token"));
    }
    let rotated = Some(text(&wire, "refresh_token")).filter(|token| !token.is_empty());
    Ok(RefreshedToken {
        access_token: access.to_owned(),
        refresh_token: Some(rotated.unwrap_or(refresh_token).to_owned()),
        expires_at: expires_in(number(&wire, "expires_in")),
        extra: Map::new(),
    })
}

// ---- AutoClaw (Go autoclaw.go) ----

const AUTOCLAW_APP_ID: &str = "100003";
const AUTOCLAW_APP_KEY: &str = "38d2391985e2369a5fb8227d8e6cd5e5";
const AUTOCLAW_CLIENT_VERSION: &str = "2.6.1";
const AUTOCLAW_REFRESH_PATH: &str = "/userapi/v1/refresh";
const AUTOCLAW_AGENT_REFRESH_PATH: &str = "/userapi/v1/agent-refresh";
/// The desktop client retries the agent endpoint on this code.
const AUTOCLAW_AGENT_CODE: i64 = 400_002;

enum Autoclaw {
    Token(RefreshedToken),
    TryAgent,
}

/// AutoClaw tokens already carry the Bearer prefix; never send "Bearer Bearer <jwt>".
fn bearer_value(token: &str) -> String {
    if token.trim().starts_with("Bearer ") {
        token.to_owned()
    } else {
        format!("Bearer {token}")
    }
}

pub(crate) async fn autoclaw(
    http: &reqwest::Client,
    default_base: &str,
    connection: &Map<String, Value>,
    refresh_token: &str,
) -> Result<RefreshedToken, Error> {
    // Connections store the device id under the camelCase key the login writes; the snake_case
    // key is what the executor passes. Both are honoured, snake_case first.
    let device_id = Some(data_str(connection, "device_id"))
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| data_str(connection, "deviceId"));
    let custom = data_str(connection, "base_url");
    let base = (if custom.is_empty() { default_base } else { custom }).trim_end_matches('/');
    let body = json!({"source_id": "autoclaw", "device_id": device_id, "refresh_token": refresh_token});
    let access = current_access_token(connection);
    let first = autoclaw_request(http, base, AUTOCLAW_REFRESH_PATH, &body, access).await?;
    match first {
        Autoclaw::Token(token) => Ok(token),
        Autoclaw::TryAgent => {
            match autoclaw_request(http, base, AUTOCLAW_AGENT_REFRESH_PATH, &body, access).await? {
                Autoclaw::Token(token) => Ok(token),
                Autoclaw::TryAgent => Err(bad_answer(
                    "autoclaw",
                    &format!("agent refresh failed: code={AUTOCLAW_AGENT_CODE}"),
                )),
            }
        }
    }
}

async fn autoclaw_request(
    http: &reqwest::Client,
    base: &str,
    path: &str,
    body: &Value,
    access_token: &str,
) -> Result<Autoclaw, Error> {
    let timestamp = now().to_string();
    let sign = md5_hex(&format!("{AUTOCLAW_APP_ID}&{timestamp}&{AUTOCLAW_APP_KEY}"));
    let mut request = http
        .post(format!("{base}{path}"))
        .header("Accept", "application/json")
        .header("User-Agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0 Safari/537.36")
        .header("X-Auth-Appid", AUTOCLAW_APP_ID)
        .header("X-Auth-TimeStamp", timestamp)
        .header("X-Auth-Sign", sign)
        .header("X-Product", "autoclaw")
        .header("X-Version", AUTOCLAW_CLIENT_VERSION)
        .header("X-Tm", "win")
        .header("X-Lang", "zh-CN")
        .json(body);
    if !access_token.is_empty() {
        request = request.header("Authorization", bearer_value(access_token));
    }
    let refresh_token = text(body, "refresh_token");
    let (status, bytes) = send(request, "autoclaw refresh request failed").await?;
    if !(200..300).contains(&status) {
        return Err(rejected(status, &bytes, refresh_token));
    }
    let envelope = parse(&bytes, "autoclaw")?;
    let code = number(&envelope, "code");
    if code == AUTOCLAW_AGENT_CODE {
        return Ok(Autoclaw::TryAgent);
    }
    let access = envelope.pointer("/data/access_token").and_then(Value::as_str).unwrap_or_default();
    let rotated = envelope.pointer("/data/refresh_token").and_then(Value::as_str).unwrap_or_default();
    // The desktop client requires a fresh refresh token on every rotation: reusing the stale one
    // would break the next refresh.
    if code != 0 || access.is_empty() || rotated.trim().is_empty() {
        return Err(bad_answer("autoclaw", &format!("refresh failed: code={code}")));
    }
    Ok(Autoclaw::Token(RefreshedToken {
        access_token: access.to_owned(),
        refresh_token: Some(rotated.to_owned()),
        expires_at: expires_in(20 * 60 * 60),
        extra: Map::new(),
    }))
}

// ---- Kiro (Go kiro.go) ----

/// AWS SSO OIDC tokens refresh with the per-account client credentials; Kiro social tokens use the
/// desktop refresh endpoint. `resolve` maps a vendor URL to the one to dial.
pub(crate) async fn kiro(
    http: &reqwest::Client,
    resolve: &(dyn Fn(&str) -> String + Sync),
    connection: &Map<String, Value>,
    refresh_token: &str,
) -> Result<RefreshedToken, Error> {
    let access = current_access_token(connection);
    let (client_id, client_secret) = (data_str(connection, "clientId"), data_str(connection, "clientSecret"));
    if !client_id.is_empty() && !client_secret.is_empty() {
        let region = Some(data_str(connection, "region"))
            .filter(|region| !region.is_empty())
            .unwrap_or("us-east-1");
        if !valid_region(region) {
            return Err(Error::BadRequest(format!("kiro: invalid region {region:?}")));
        }
        let url = resolve(&format!("https://oidc.{region}.amazonaws.com/token"));
        let body = json!({
            "clientId": client_id, "clientSecret": client_secret,
            "refreshToken": refresh_token, "grantType": "refresh_token",
        });
        return kiro_exchange(http, &url, &body, client_id, access, refresh_token).await;
    }
    let url = resolve("https://prod.us-east-1.auth.desktop.kiro.dev/refreshToken");
    kiro_exchange(http, &url, &json!({"refreshToken": refresh_token}), refresh_token, access, refresh_token).await
}

async fn kiro_exchange(
    http: &reqwest::Client,
    url: &str,
    body: &Value,
    identity_seed: &str,
    access: &str,
    refresh_token: &str,
) -> Result<RefreshedToken, Error> {
    // A dropped packet or an unparsable 200 says nothing about the grant: the current token rides
    // on, expired, so the next request refreshes again instead of retiring a healthy account.
    let soft = || {
        Ok(RefreshedToken {
            access_token: access.to_owned(),
            refresh_token: None,
            expires_at: Some(now()),
            extra: Map::new(),
        })
    };
    let (user_agent, amz_user_agent) = busbar_executor::kiro_identity_headers(identity_seed, "runtime");
    let request = http
        .post(url)
        .header("User-Agent", user_agent)
        .header("x-amz-user-agent", amz_user_agent)
        .header("Accept", "application/json")
        .json(body);
    let Ok((status, bytes)) = send(request, "kiro refresh").await else {
        return soft();
    };
    if status != 200 {
        return Err(rejected(status, &bytes, refresh_token));
    }
    let Some(wire) = serde_json::from_slice::<Value>(&bytes).ok().filter(Value::is_object) else {
        return soft();
    };
    let new_access = text(&wire, "accessToken");
    if new_access.is_empty() {
        return Err(bad_answer("kiro", "empty access token in refresh response"));
    }
    let rotated = Some(text(&wire, "refreshToken")).filter(|token| !token.is_empty());
    Ok(RefreshedToken {
        access_token: new_access.to_owned(),
        refresh_token: Some(rotated.unwrap_or(refresh_token).to_owned()),
        expires_at: Some(now().saturating_add(number(&wire, "expiresIn").max(0))),
        extra: Map::new(),
    })
}

// ---- ChatGPT / SIWC (Go chatgpt.go) ----

const CHATGPT_RESOURCE: &str = "https://api.openai.com/v1";
const CHATGPT_CLIENT_ID_PREFIX: &str = "oaiapp_";
pub(crate) const CHATGPT_PLAN_SCOPE: &str = "chatgpt.tokens.use.direct";
/// OAuth error codes only a re-login fixes; anything else is a temporary failure.
const CHATGPT_UNRECOVERABLE_CODES: [&str; 7] = [
    "invalid_grant",
    "invalid_refresh_token",
    "token_expired",
    "refresh_token_expired",
    "refresh_token_invalidated",
    "refresh_token_reused",
    "invalid_client",
];

/// The stored not-before gate: epoch seconds (number or numeric string) or an RFC 3339 string.
pub(crate) fn chatgpt_earliest_refresh_at(value: &Value) -> Option<DateTime<Utc>> {
    let seconds = |secs: f64| (secs > 0.0).then(|| DateTime::from_timestamp(secs as i64, 0)).flatten();
    match value {
        Value::Number(n) => seconds(n.as_f64()?),
        Value::String(raw) => {
            let raw = raw.trim();
            raw.parse::<f64>()
                .ok()
                .and_then(seconds)
                .or_else(|| parse_expiry(&Value::String(raw.to_owned())))
        }
        _ => None,
    }
}

/// The OAuth error code of a refused refresh, flat (`"error": "x"`) or nested (`"error": {"code"}`).
fn chatgpt_error_code(body: &[u8]) -> String {
    let Ok(wire) = serde_json::from_slice::<Value>(body) else {
        return String::new();
    };
    match wire.get("error") {
        Some(Value::String(code)) => code.clone(),
        Some(Value::Object(error)) => error
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        _ => String::new(),
    }
}

pub(crate) async fn chatgpt(
    http: &reqwest::Client,
    url: &str,
    connection: &Map<String, Value>,
    refresh_token: &str,
) -> Result<RefreshedToken, Error> {
    let client_id = data_str(connection, "clientId");
    if !client_id.starts_with(CHATGPT_CLIENT_ID_PREFIX) || refresh_token.is_empty() {
        // Without the issued client id the refresh can only be refused, and a refused refresh
        // token can be spent by the retry: fail as unrecoverable so the row parks.
        return Err(Error::Unauthorized(
            "chatgpt refresh needs the issued client id; re-login required".into(),
        ));
    }
    let stored = provider_data(connection);
    // Before the grant's earliest_refresh_at OpenAI refuses the refresh: pass the current token
    // through while it still works, and report a temporary failure once it does not.
    let gated = stored
        .and_then(|data| data.get("earliestRefreshAt"))
        .and_then(chatgpt_earliest_refresh_at)
        .is_some_and(|earliest| earliest > Utc::now());
    if gated {
        if let Some(expires) = connection
            .get("expiresAt")
            .and_then(parse_expiry)
            .filter(|expires| *expires > Utc::now())
        {
            return Ok(RefreshedToken {
                access_token: current_access_token(connection).to_owned(),
                refresh_token: Some(refresh_token.to_owned()),
                expires_at: Some(expires.timestamp()),
                extra: Map::new(),
            });
        }
        return Err(Error::Upstream {
            status: 503,
            body: "chatgpt refresh_not_ready: grant is not refreshable before earliest_refresh_at".into(),
        });
    }
    let request = http
        .post(url)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("Accept", "application/json")
        .body(form(&[
            ("grant_type", "refresh_token"),
            ("client_id", client_id),
            ("refresh_token", refresh_token),
            ("resource", CHATGPT_RESOURCE),
        ]));
    let (status, bytes) = send(request, "chatgpt POST").await?;
    if status != 200 {
        // An echo of the request would carry the refresh token, so only the OAuth error code
        // travels with the failure.
        let code = chatgpt_error_code(&bytes);
        let body = if CHATGPT_UNRECOVERABLE_CODES.contains(&code.as_str()) {
            code
        } else {
            safe_error_body(&bytes, &[refresh_token])
        };
        return Err(Error::Upstream { status, body });
    }
    let wire = parse(&bytes, "chatgpt")?;
    let access = text(&wire, "access_token");
    let lifetime = number(&wire, "expires_in");
    if access.is_empty() || lifetime <= 0 {
        return Err(bad_answer("chatgpt", "refresh returned no usable token"));
    }
    let mut update = Map::new();
    match wire.get("earliest_refresh_at").and_then(Value::as_f64).filter(|at| *at > 0.0) {
        Some(at) => {
            update.insert("earliestRefreshAt".into(), json!(at));
        }
        // The endpoint may answer null: keep the stored gate rather than clearing it.
        None => {
            if let Some(gate) = stored.and_then(|data| data.get("earliestRefreshAt")) {
                update.insert("earliestRefreshAt".into(), gate.clone());
            }
        }
    }
    let scopes = text(&wire, "scope")
        .split_whitespace()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if !scopes.is_empty() {
        update.insert("planScopeGranted".into(), json!(scopes.iter().any(|scope| scope == CHATGPT_PLAN_SCOPE)));
        update.insert("scopes".into(), json!(scopes));
    }
    let mut extra = Map::new();
    if !update.is_empty() {
        extra.insert("providerSpecificData".into(), Value::Object(update));
    }
    let rotated = Some(text(&wire, "refresh_token")).filter(|token| !token.is_empty());
    Ok(RefreshedToken {
        access_token: access.to_owned(),
        refresh_token: Some(rotated.unwrap_or(refresh_token).to_owned()),
        expires_at: expires_in(lifetime),
        extra,
    })
}

// ---- Cline (Go cline.go) ----

fn cline_message(error: &Error) -> String {
    error.to_string().to_lowercase()
}

/// `data.<key>` when it is a non-empty string, else the same member of the top-level document.
fn cline_field<'a>(wire: &'a Value, data: Option<&'a Value>, key: &str) -> &'a str {
    data.map(|data| text(data, key))
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| text(wire, key))
}

pub(crate) async fn cline(
    http: &reqwest::Client,
    url: &str,
    provider: &str,
    refresh_token: &str,
) -> Result<RefreshedToken, Error> {
    let body = json!({"refreshToken": refresh_token, "grantType": "refresh_token", "clientType": "extension"});
    let build = |client: &reqwest::Client| {
        let mut request = client
            .post(url)
            .header("Accept", "application/json")
            .json(&body);
        for (name, value) in crate::flows::cline::identity_headers() {
            request = request.header(name, value);
        }
        request
    };
    let label = format!("{provider} request failed");
    let mut answer = send(build(http), &label).await;
    // A proxy that refuses the exchange hides the vendor's own answer: try once without it, and
    // keep the first answer (a 403's payload included) when that fails too.
    let blocked = match &answer {
        Ok((status, _)) => *status == 403,
        Err(error) => {
            let message = cline_message(error);
            ["forbidden", "proxy", "connect tunnel failed", "blocked-by-allowlist"]
                .iter()
                .any(|marker| message.contains(marker))
        }
    };
    // The outbound proxy setting is never routed around.
    if blocked
        && !busbar_executor::egress::outbound_proxy_claims(url)
        && let Ok(direct) = reqwest::Client::builder().no_proxy().timeout(TIMEOUT).build()
        && let Ok(direct_answer) = send(build(&direct), &label).await
    {
        answer = Ok(direct_answer);
    }
    let (status, bytes) = answer?;
    if status != 200 {
        return Err(rejected(status, &bytes, refresh_token));
    }
    let wire = parse(&bytes, provider)?;
    let failed = wire.get("success").and_then(Value::as_bool) != Some(true);
    if failed
        && let Some(error) = wire.get("error").filter(|error| !error.is_null())
    {
        let shown = error.as_str().map_or_else(|| error.to_string(), str::to_owned);
        if !shown.is_empty() {
            return Err(bad_answer(provider, &format!("refresh failed: {shown}")));
        }
    }
    let data = wire.get("data").filter(|data| data.is_object());
    let pick = |key: &str| cline_field(&wire, data, key);
    let access = pick("accessToken");
    if access.is_empty() {
        return Err(bad_answer(provider, "no accessToken found in response"));
    }
    let rotated = Some(pick("refreshToken")).filter(|token| !token.is_empty());
    let mut lifetime = [data.map_or(0, |data| number(data, "expiresIn")), number(&wire, "expiresIn")]
        .into_iter()
        .find(|seconds| *seconds > 0)
        .unwrap_or(3600);
    // An absolute expiry still in the future is more exact than the relative one.
    if let Ok(at) = chrono::DateTime::parse_from_rfc3339(pick("expiresAt")) {
        let remaining = at.timestamp() - now();
        if remaining > 0 {
            lifetime = remaining;
        }
    }
    Ok(RefreshedToken {
        access_token: access.to_owned(),
        refresh_token: Some(rotated.unwrap_or(refresh_token).to_owned()),
        expires_at: expires_in(lifetime),
        extra: Map::new(),
    })
}

// ---- WorkBuddy (Go workbuddy.go) ----

pub(crate) async fn workbuddy(
    http: &reqwest::Client,
    url: &str,
    refresh_token: &str,
) -> Result<RefreshedToken, Error> {
    let request = http
        .post(url)
        .header("User-Agent", "WorkBuddy/5.5.6")
        .header("X-Product", "SaaS")
        .header("X-IDE-Type", "WorkBuddy")
        .header("X-IDE-Name", "WorkBuddy")
        .header("X-IDE-Version", "5.5.6")
        .header("X-Requested-With", "XMLHttpRequest")
        .header("X-Domain", "www.workbuddy.ai")
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .header("X-Refresh-Token", refresh_token)
        .body("{}");
    let (status, bytes) = send(request, "workbuddy POST").await?;
    if status != 200 {
        return Err(rejected(status, &bytes, refresh_token));
    }
    let wire = parse(&bytes, "workbuddy")?;
    let code = number(&wire, "code");
    let access = wire.pointer("/data/accessToken").and_then(Value::as_str).unwrap_or_default();
    if code != 0 || access.is_empty() {
        return Err(bad_answer("workbuddy", &format!("refresh returned no token (code {code})")));
    }
    let rotated = wire
        .pointer("/data/refreshToken")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty());
    // A long-lived gateway token: a zero expiry would re-select the row on every background tick.
    let lifetime = Some(wire.pointer("/data/expiresIn").and_then(Value::as_i64).unwrap_or(0))
        .filter(|seconds| *seconds > 0)
        .unwrap_or(365 * 24 * 60 * 60);
    Ok(RefreshedToken {
        access_token: access.to_owned(),
        refresh_token: Some(rotated.unwrap_or(refresh_token).to_owned()),
        expires_at: expires_in(lifetime),
        extra: Map::new(),
    })
}

// ---- Perch (Busbar `refreshPerchToken`) ----

/// Supabase GoTrue through Perch's proxy. It rotates the refresh token on every call and revokes
/// the old one, so the new one must be stored and a spent one means signing in again.
pub(crate) async fn perch(
    http: &reqwest::Client,
    connection: &Map<String, Value>,
    refresh_token: &str,
) -> Result<RefreshedToken, Error> {
    let (base, anon_key) = (data_str(connection, "supabaseUrl"), data_str(connection, "anonKey"));
    if base.is_empty() || anon_key.is_empty() {
        return Err(Error::BadRequest("perch refresh needs supabaseUrl and anonKey in providerSpecificData".into()));
    }
    let request = http
        .post(format!("{}/auth/v1/token?grant_type=refresh_token", base.trim_end_matches('/')))
        .header("Accept", "application/json")
        .header("apikey", anon_key)
        .json(&json!({"refresh_token": refresh_token}));
    let (status, bytes) = send(request, "perch POST").await?;
    if status != 200 {
        return Err(rejected(status, &bytes, refresh_token));
    }
    let wire = parse(&bytes, "perch")?;
    let access = text(&wire, "access_token");
    if access.is_empty() {
        return Err(bad_answer("perch", "refresh returned no access token"));
    }
    Ok(RefreshedToken {
        access_token: access.to_owned(),
        refresh_token: Some(Some(text(&wire, "refresh_token")).filter(|token| !token.is_empty()).unwrap_or(refresh_token).to_owned()),
        expires_at: expires_in(number(&wire, "expires_in")),
        extra: Map::new(),
    })
}

// ---- Nous (Go nous.go) ----

pub(crate) async fn nous(
    http: &reqwest::Client,
    token_url: &str,
    agent_key_url: &str,
    refresh_token: &str,
) -> Result<RefreshedToken, Error> {
    let request = http
        .post(token_url)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("Accept", "application/json")
        .header("x-nous-refresh-token", refresh_token)
        .body(form(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
            ("client_id", "hermes-cli"),
        ]));
    let (status, bytes) = send(request, "nous token refresh failed").await?;
    if !(200..300).contains(&status) {
        return Err(rejected(status, &bytes, refresh_token));
    }
    let wire = parse(&bytes, "nous")?;
    let access = text(&wire, "access_token");
    if access.is_empty() {
        return Err(bad_answer("nous", "token refresh returned no access_token"));
    }
    let rotated = Some(text(&wire, "refresh_token")).filter(|token| !token.is_empty());
    let lifetime = Some(number(&wire, "expires_in")).filter(|seconds| *seconds > 0).unwrap_or(3600);
    // The agent key is what requests carry; the access token stands in when none can be minted.
    let api_key = nous_agent_key(http, agent_key_url, access)
        .await
        .unwrap_or_else(|| access.to_owned());
    Ok(RefreshedToken {
        access_token: access.to_owned(),
        refresh_token: Some(rotated.unwrap_or(refresh_token).to_owned()),
        expires_at: expires_in(lifetime),
        extra: Map::from_iter([("apiKey".to_owned(), json!(api_key))]),
    })
}

async fn nous_agent_key(http: &reqwest::Client, url: &str, access_token: &str) -> Option<String> {
    let request = http
        .post(url)
        .header("Accept", "application/json")
        .header("Authorization", format!("Bearer {access_token}"))
        .json(&json!({"min_ttl_seconds": 7200}));
    let (status, bytes) = send(request, "nous agent key").await.ok()?;
    if !(200..300).contains(&status) {
        return None;
    }
    let key = serde_json::from_slice::<Value>(&bytes).ok()?;
    Some(text(&key, "api_key").to_owned()).filter(|key| !key.is_empty())
}

// ---- OpenCode Console (Go opencode_console.go) ----

const OPENCODE_CLIENT_ID: &str = "opencode-cli";
/// The CLI's own agent string; the Console rejects the default one on its device endpoints.
const OPENCODE_USER_AGENT: &str = "opencode/1.18.31";

/// One Console grant serves both the Go and the Zen lane. A 400 naming `invalid_grant` is the only
/// answer that means the sign-in is gone; anything else stays transient.
pub(crate) async fn opencode_console(
    http: &reqwest::Client,
    url: &str,
    refresh_token: &str,
) -> Result<RefreshedToken, Error> {
    let request = http
        .post(url)
        .header("Accept", "application/json")
        .header("User-Agent", OPENCODE_USER_AGENT)
        .json(&json!({"grant_type": "refresh_token", "refresh_token": refresh_token, "client_id": OPENCODE_CLIENT_ID}));
    let (status, bytes) = send(request, "opencode console POST").await?;
    // The body is read before the status is judged so a rejected grant's error field reaches the
    // classification even when the document is not the token shape.
    let wire = serde_json::from_slice::<Value>(&bytes).ok();
    let error = wire.as_ref().map_or("", |wire| text(wire, "error"));
    if status != 200 || !error.is_empty() {
        let status = match (error, status) {
            ("invalid_grant", _) => 400,
            (_, 200) => 502,
            (_, other) => other,
        };
        return Err(rejected(status, &bytes, refresh_token));
    }
    let wire = wire.ok_or_else(|| bad_answer("opencode console", "parse response"))?;
    let access = text(&wire, "access_token");
    if access.is_empty() {
        return Err(bad_answer("opencode console", "empty access token"));
    }
    let rotated = Some(text(&wire, "refresh_token")).filter(|token| !token.is_empty());
    let lifetime = Some(number(&wire, "expires_in")).filter(|seconds| *seconds > 0).unwrap_or(3600);
    let mut extra = Map::new();
    let org = text(&wire, "org_id");
    if !org.is_empty() {
        extra.insert("providerSpecificData".into(), json!({"orgId": org}));
    }
    Ok(RefreshedToken {
        access_token: access.to_owned(),
        refresh_token: Some(rotated.unwrap_or(refresh_token).to_owned()),
        expires_at: expires_in(lifetime),
        extra,
    })
}

// ---- MiniMax Code (Go minimax_code.go) ----

/// MiniMax Code refresh tokens are single use and rotate on every refresh; the answer without a
/// rotated token keeps the old one, and one without a lifetime gets an hour so the connection is
/// not refreshed again on every request.
pub(crate) async fn minimax_code(
    http: &reqwest::Client,
    url: &str,
    provider: &str,
    refresh_token: &str,
) -> Result<RefreshedToken, Error> {
    let request = http
        .post(url)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("Accept", "application/json")
        .body(form(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
            ("client_id", "mcode-public"),
            ("scope", "agent.default"),
            ("audience", "agent-backend"),
        ]));
    let (status, bytes) = send(request, &format!("{provider}: POST")).await?;
    if status != 200 {
        return Err(rejected(status, &bytes, refresh_token));
    }
    let wire = parse(&bytes, provider)?;
    let access = text(&wire, "access_token");
    if access.is_empty() {
        return Err(bad_answer(provider, "empty access token"));
    }
    let rotated = Some(text(&wire, "refresh_token")).filter(|token| !token.is_empty());
    let lifetime = Some(number(&wire, "expires_in")).filter(|seconds| *seconds > 0).unwrap_or(3600);
    Ok(RefreshedToken {
        access_token: access.to_owned(),
        refresh_token: Some(rotated.unwrap_or(refresh_token).to_owned()),
        expires_at: expires_in(lifetime),
        extra: Map::new(),
    })
}
