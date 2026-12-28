//! ZCode start-plan gateway (Go `zcode.go`, `zcode_envelope.go`, `zcode_stealth.go`).
//!
//! The gateway wants the plan JWT, an Anthropic Messages body carrying the exact three-block
//! identity system prompt, and the shipped client's identity header bundle. Drain conditions
//! arrive as a JSON envelope inside an HTTP 200 and are mapped to the account-scoped status
//! the rest of the pipeline classifies.
//!
//! The Go lane also dials with a captured BoringSSL ClientHello (uTLS) and fetch-sorted header
//! order. The rustls stack cannot reproduce that ClientHello, so this port keeps the parts that
//! are expressible: HTTP/1.1 only, lower-case header names, and the same lane selection.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures::StreamExt;
use hmac::{Hmac, Mac};
use busbar_core::{ClientFormat, Error, Result};
use busbar_providers::registry::{AuthScheme, ProviderFormat};
use busbar_translator::claude;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::Sha256;

use crate::{
    ExecBody, ExecMetrics, ExecRequest, ExecResponse, Executor,
    executors::ClaudeExecutor, shared_http_pool,
};

const APP_VERSION: &str = "4.2.1";
const RELEASE_CHANNEL: &str = "production";
const SESSION_PREFIX: &str = "session_";
const DEFAULT_MAX_TOKENS: u64 = 8192;
/// In-place retries for the gateway's model-concurrency answer (3009): another account
/// cannot help because the slot is per model.
const CONCURRENCY_RETRIES: u32 = 3;
const MAX_ENVELOPE_BYTES: usize = 1 << 20;

#[derive(Debug, Default, Deserialize, PartialEq, Eq, Clone)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct IdentityAsset {
    pub cli_prefix: String,
    pub stable_prefix: String,
    pub anthropic_version: String,
    pub anthropic_beta: String,
    #[serde(rename = "sdkUserAgent")]
    pub sdk_user_agent: String,
}

static IDENTITY: LazyLock<std::result::Result<IdentityAsset, String>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("zcode_identity_system.json")).map_err(|error| {
        format!("executor.zcodeIdentity: parse embedded zcode_identity_system.json: {error}")
    })
});

/// The decoded identity asset; the request path checks [`identity_error`] first.
pub(crate) fn identity_values() -> IdentityAsset {
    IDENTITY.clone().unwrap_or_default()
}

pub(crate) fn identity_error() -> Option<String> {
    IDENTITY.clone().err()
}

fn env_or(key: &str, fallback: &str) -> String {
    std::env::var(key)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| fallback.to_owned())
}

pub(crate) fn app_ver() -> String {
    env_or("ZCODE_IDENTITY_APP_VERSION", APP_VERSION)
}

/// Node `process.platform`-style OS category (the client's `normalizeOsCategory`).
pub(crate) fn os_category_for(os: &str) -> &'static str {
    match os {
        "darwin" | "macos" => "macos",
        "windows" => "windows",
        _ => "linux",
    }
}

/// `${platform}-${arch}` from Node's `process.platform`/`process.arch` spellings.
pub(crate) fn platform_for(os: &str, arch: &str) -> String {
    let platform = if os == "windows" { "win32" } else { os };
    let arch = match arch {
        "amd64" | "x86_64" => "x64",
        "386" | "x86" => "ia32",
        "aarch64" => "arm64",
        other => other,
    };
    format!("{platform}-{arch}")
}

fn platform() -> String {
    let configured = env_or("ZCODE_IDENTITY_PLATFORM", "");
    if !configured.is_empty() {
        return configured;
    }
    let os = if cfg!(target_os = "macos") {
        "darwin"
    } else {
        std::env::consts::OS
    };
    platform_for(os, std::env::consts::ARCH)
}

fn timezone() -> String {
    let configured = env_or("ZCODE_IDENTITY_TIMEZONE", "");
    if !configured.is_empty() {
        return configured;
    }
    std::fs::read_link("/etc/localtime")
        .ok()
        .and_then(|target| {
            target
                .to_string_lossy()
                .split_once("zoneinfo/")
                .map(|(_, zone)| zone.to_owned())
        })
        .filter(|zone| zone.contains('/'))
        .unwrap_or_else(|| "UTC".into())
}

pub(crate) fn sdk_user_agent() -> String {
    let agent = identity_values().sdk_user_agent;
    if agent.is_empty() {
        format!("ZCode/{}", app_ver())
    } else {
        agent
    }
}

fn random_hex(bytes: usize) -> String {
    hex::encode(rand::random::<[u8; 16]>())[..bytes * 2].to_owned()
}

/// Stable `session_<32hex>` from the conversation key via HMAC keyed by the connection's seed.
pub(crate) fn session_id(conversation_key: &str, seed: &str) -> String {
    if conversation_key.is_empty() {
        return format!("{SESSION_PREFIX}{}", random_hex(16));
    }
    let seed = seed.trim();
    let seed = if seed.is_empty() {
        env_or("ZCODE_SESSION_SEED", "9router-zcode")
    } else {
        seed.to_owned()
    };
    let mut mac =
        Hmac::<Sha256>::new_from_slice(seed.as_bytes()).expect("HMAC accepts any key length");
    mac.update(&[0]);
    mac.update(conversation_key.as_bytes());
    format!(
        "{SESSION_PREFIX}{}",
        &hex::encode(mac.finalize().into_bytes())[..32]
    )
}

/// The identity header bundle the plan gateway inspects (lower-case names).
pub(crate) fn llm_headers(
    session: &str,
    request: &str,
    trace: &str,
    query: &str,
    device_mid: &str,
) -> HashMap<String, String> {
    let asset = identity_values();
    let mut headers: HashMap<String, String> = [
        ("http-referer", "https://zcode.z.ai".to_owned()),
        ("user-agent", sdk_user_agent()),
        ("x-title", "Z Code@electron".to_owned()),
        (
            "x-release-channel",
            env_or("ZCODE_IDENTITY_RELEASE_CHANNEL", RELEASE_CHANNEL),
        ),
        ("x-client-language", env_or("ZCODE_IDENTITY_LANGUAGE", "en")),
        ("x-client-timezone", timezone()),
        ("x-zcode-agent", "glm".to_owned()),
        ("x-platform", platform()),
        (
            "x-os-category",
            os_category_for(std::env::consts::OS).to_owned(),
        ),
        ("x-zcode-app-version", app_ver()),
        ("anthropic-version", asset.anthropic_version),
        ("anthropic-beta", asset.anthropic_beta),
        ("x-zcode-session-type", "main".to_owned()),
        ("x-zcode-query-source", "main_turn".to_owned()),
    ]
    .into_iter()
    .map(|(name, value)| (name.to_owned(), value))
    .collect();
    // The shipped client sends X-Os-Version only when its context carries one.
    let os_version = env_or("ZCODE_IDENTITY_OS_VERSION", "");
    if !os_version.is_empty() {
        headers.insert("x-os-version".into(), os_version);
    }
    for (name, value) in [
        ("x-device-mid", device_mid),
        ("x-session-id", session),
        ("x-request-id", request),
        ("x-zcode-trace-id", trace),
        ("x-query-id", query),
    ] {
        if !value.is_empty() {
            headers.insert(name.into(), value.to_owned());
        }
    }
    headers
}

/// Collapses the client `system` field (string or array) to one string.
pub(crate) fn normalize_system(system: Option<&Value>) -> String {
    match system {
        Some(Value::String(text)) => text.trim().to_owned(),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| match item {
                Value::String(text) => Some(text.as_str()),
                Value::Object(object) => object.get("text").and_then(Value::as_str),
                _ => None,
            })
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n")
            .trim()
            .to_owned(),
        _ => String::new(),
    }
}

/// The mandatory three-block system the gateway content-inspects byte for byte.
pub(crate) fn system_blocks(client_system: Option<&Value>) -> Vec<Value> {
    let dynamic = normalize_system(client_system);
    let dynamic_text = if dynamic.is_empty() {
        String::new()
    } else {
        format!("\n\n{dynamic}")
    };
    let asset = identity_values();
    vec![
        json!({"type": "text", "text": asset.cli_prefix}),
        json!({"type": "text", "text": asset.stable_prefix, "cache_control": {"type": "ephemeral"}}),
        json!({"type": "text", "text": dynamic_text, "cache_control": {"type": "ephemeral"}}),
    ]
}

fn metadata_user_id(device_id: &str, session: &str, account_uuid: &str) -> String {
    json!({"device_id": device_id, "account_uuid": account_uuid, "session_id": session}).to_string()
}

/// Rewrites a Claude body for the plan endpoint: identity system blocks, `metadata.user_id`
/// and a default `max_tokens`.
fn shape_plan_body(body: &mut Value, session: &str, device_id: &str, account_uuid: &str) {
    let Some(object) = body.as_object_mut() else {
        return;
    };
    let blocks = system_blocks(object.get("system"));
    object.insert("system".into(), Value::Array(blocks));
    let metadata = object.entry("metadata").or_insert_with(|| json!({}));
    if !metadata.is_object() {
        *metadata = json!({});
    }
    metadata["user_id"] = json!(metadata_user_id(device_id, session, account_uuid));
    if object.get("max_tokens").is_none_or(Value::is_null) {
        object.insert("max_tokens".into(), json!(DEFAULT_MAX_TOKENS));
    }
}

fn conn_string(data: &Map<String, Value>, key: &str) -> String {
    data.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .or_else(|| {
            data.get("providerSpecificData")
                .and_then(|psd| psd.get(key))
                .and_then(Value::as_str)
                .map(str::trim)
        })
        .unwrap_or_default()
        .to_owned()
}

/// The plan JWT: the connection credential, then its stored copies, then `ZCODE_PLAN_JWT`.
pub(crate) fn resolve_jwt(api_key: &str, data: &Map<String, Value>) -> String {
    let trimmed = api_key.trim();
    if !trimmed.is_empty() {
        return trimmed.to_owned();
    }
    for field in ["apiKey", "accessToken"] {
        if let Some(value) = data.get(field).and_then(Value::as_str).map(str::trim)
            && !value.is_empty()
        {
            return value.to_owned();
        }
    }
    env_or("ZCODE_PLAN_JWT", "")
}

fn uuid_v4() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// Whether the lane dials the https plan gateway directly (a relay owns its own dial).
pub(crate) fn uses_stealth(base_url: &str, relayed: bool) -> bool {
    base_url.starts_with("https://") && !relayed
}

fn envelope_code(body: &[u8]) -> Option<f64> {
    serde_json::from_slice::<Value>(body)
        .ok()?
        .get("code")?
        .as_f64()
}

/// A 429 body carrying the model-concurrency code (3009). 3008 is account-wide and rotates.
pub(crate) fn is_concurrency_envelope(body: &[u8]) -> bool {
    envelope_code(body) == Some(3009.0)
}

/// The no-op ACK: a success-shaped envelope with a log id but no completion payload.
pub(crate) fn is_bare_ack(body: &[u8]) -> bool {
    let Ok(Value::Object(ack)) = serde_json::from_slice::<Value>(body) else {
        return false;
    };
    let code_zero = match ack.get("code") {
        Some(Value::Number(code)) => code.as_f64() == Some(0.0),
        Some(Value::String(code)) => code.trim() == "0",
        _ => false,
    };
    let text = |key: &str| ack.get(key).and_then(Value::as_str).unwrap_or_default();
    code_zero
        && !text("logid").is_empty()
        && text("msg").trim().is_empty()
        && text("type").is_empty()
        && !ack.contains_key("content")
}

/// Client-facing error for the bare ACK, keeping the envelope so the log id can be quoted.
pub(crate) fn ack_error_body(envelope: &[u8]) -> Vec<u8> {
    let upstream: Value = serde_json::from_slice(envelope).unwrap_or(Value::Null);
    json!({
        "error": {
            "message": "ZCode start-plan gateway acknowledged the request without returning a completion",
            "type": "upstream_error",
            "code": 502,
        },
        "upstream_body": upstream,
    })
    .to_string()
    .into_bytes()
}

/// Maps the gateway's business-error envelope onto the status the pipeline classifies.
/// Returns the status and whether the response is an error.
pub(crate) fn envelope_error(status: u16, body: &[u8]) -> (u16, bool) {
    if status != 200 {
        return (status, status >= 400);
    }
    let Ok(Value::Object(envelope)) = serde_json::from_slice::<Value>(body) else {
        return (status, false);
    };
    let code = envelope.get("code").and_then(Value::as_f64).unwrap_or(0.0);
    if code == 0.0 && is_bare_ack(body) {
        return (502, true);
    }
    if code == 0.0 {
        return (status, false);
    }
    let mapped = match code as i64 {
        1005 | 1113 | 3009 | 3008 => 429,
        // 3012 is the identity gate (the gateway sends 405); 403 is already account-scoped.
        _ => 403,
    };
    (mapped, true)
}

pub struct ZcodeExecutor;

fn header_pairs(headers: &HashMap<String, String>) -> Vec<(String, String)> {
    let mut pairs: Vec<(String, String)> = headers
        .iter()
        .map(|(name, value)| (name.to_lowercase(), value.clone()))
        .collect();
    // The fetch layer lower-cases names and iterates them sorted (Go `zcodeWireHeaderOrder`).
    pairs.sort();
    pairs
}

async fn send_plan(
    client: &impl crate::relay::Dial,
    base: &str,
    headers: &[(String, String)],
    body: &Value,
    stealth: bool,
) -> Result<reqwest::Response> {
    let mut request = client.post(base).json(body);
    if stealth {
        // The shipped client's fetch layer never negotiates h2.
        request = request.version(http::Version::HTTP_11);
    }
    for (name, value) in headers {
        request = request.header(name, value);
    }
    request
        .send()
        .await
        .map_err(|error| Error::Transport(error.to_string()))
}

#[async_trait]
impl Executor for ZcodeExecutor {
    async fn execute(&self, mut req: ExecRequest) -> Result<ExecResponse> {
        // The asset drives every header and system block; a decode failure must surface here
        // rather than as an opaque 3012 from the gateway.
        if let Some(error) = identity_error() {
            return Err(Error::Transport(error));
        }
        let jwt = resolve_jwt(&req.credential, &req.conn_data);
        if jwt.is_empty() {
            return Err(Error::Unauthorized(
                "no ZCode plan JWT available — add a zcode connection via the dashboard (Login button) or set ZCODE_PLAN_JWT".into(),
            ));
        }
        let device_id = match conn_string(&req.conn_data, "deviceId") {
            id if !id.is_empty() => id,
            _ => uuid_v4(),
        };
        let device_mid = match conn_string(&req.conn_data, "deviceMid") {
            mid if !mid.is_empty() => mid,
            _ => device_id.clone(),
        };
        let account_uuid = conn_string(&req.conn_data, "accountUUID");
        let session = session_id(&req.session_id, &conn_string(&req.conn_data, "sessionSeed"));
        let request_id = uuid_v4();

        let client_format = req.client_format;
        if client_format == ClientFormat::Responses {
            req.body = serde_json::from_slice(
                &busbar_translator::responses::responses_to_chat_request(&serde_json::to_vec(
                    &req.body,
                )?)?
                .body,
            )?;
        }
        if client_format != ClientFormat::Claude {
            req.body = claude::translate_openai_to_claude_request(&req.body);
        }
        shape_plan_body(&mut req.body, &session, &device_id, &account_uuid);

        let base = req
            .conn_data
            .get("baseUrl")
            .and_then(Value::as_str)
            .unwrap_or(&req.upstream.url)
            .to_owned();
        let relayed = req
            .conn_data
            .get("relayUrl")
            .and_then(Value::as_str)
            .is_some_and(|url| !url.is_empty());
        let stealth = uses_stealth(&base, relayed);
        let client = shared_http_pool()
            .egress_client(req.proxy_url.as_deref(), "rustls", &base, &req.conn_data)
            .await?;
        let stream = req.stream;
        let base = base.as_str();

        // 3009 is retried in place with a short backoff; any other answer is final.
        let mut last: Option<(u16, http::HeaderMap, Bytes)> = None;
        for attempt in 0..CONCURRENCY_RETRIES {
            let request_id = if request_id.len() < 8 {
                uuid_v4()
            } else {
                request_id.clone()
            };
            let trace = uuid_v4();
            let query = format!("01a1{}", &request_id[4..]);
            let mut headers = llm_headers(&session, &request_id, &trace, &query, &device_mid);
            headers.insert("authorization".into(), format!("Bearer {jwt}"));
            headers.insert("content-type".into(), "application/json".into());
            headers.insert(
                "accept".into(),
                if stream {
                    "text/event-stream"
                } else {
                    "application/json"
                }
                .into(),
            );
            let pairs = header_pairs(&headers);

            let response = if stream {
                // Streams flow through the shared Claude pipeline; its non-2xx answers are buffered.
                let mut stream_req = req.clone();
                stream_req.upstream.headers = pairs;
                stream_req.upstream.auth_header = None;
                stream_req.upstream.auth_scheme = AuthScheme::Raw;
                stream_req.upstream.format = ProviderFormat::Claude;
                stream_req.client_format = client_format;
                let mut response = ClaudeExecutor.execute(stream_req).await?;
                if response.status == 429
                    && let ExecBody::Buffered(body) = &response.body
                    && is_concurrency_envelope(body)
                    && attempt + 1 < CONCURRENCY_RETRIES
                {
                    let body = body.clone();
                    last = Some((response.status, std::mem::take(&mut response.headers), body));
                    tokio::time::sleep(Duration::from_secs(1 << attempt)).await;
                    continue;
                }
                return Ok(response);
            } else {
                send_plan(&client, base, &pairs, &req.body, stealth).await?
            };

            let status = response.status().as_u16();
            let response_headers = response.headers().clone();
            let raw = read_limited(response).await?;
            if status == 429 && is_concurrency_envelope(&raw) {
                last = Some((status, response_headers, raw));
                if attempt + 1 < CONCURRENCY_RETRIES {
                    tokio::time::sleep(Duration::from_secs(1 << attempt)).await;
                    continue;
                }
                break;
            }
            return finish_buffered(status, response_headers, raw, client_format, &req);
        }
        let (status, headers, body) =
            last.unwrap_or_else(|| (429, http::HeaderMap::new(), Bytes::new()));
        Ok(ExecResponse {
            status,
            headers,
            body: ExecBody::Buffered(body),
            metrics: Arc::new(ExecMetrics::default()),
        })
    }
}

async fn read_limited(response: reqwest::Response) -> Result<Bytes> {
    let mut stream = response.bytes_stream();
    let mut out = Vec::new();
    while let Some(chunk) = stream.next().await {
        out.extend_from_slice(&chunk.map_err(|error| Error::Transport(error.to_string()))?);
        if out.len() >= MAX_ENVELOPE_BYTES * 64 {
            break;
        }
    }
    Ok(out.into())
}

fn buffered(status: u16, headers: http::HeaderMap, body: impl Into<Bytes>) -> ExecResponse {
    ExecResponse {
        status,
        headers,
        body: ExecBody::Buffered(body.into()),
        metrics: Arc::new(ExecMetrics::default()),
    }
}

/// Non-stream result: envelope errors become their mapped status; a real Claude completion is
/// translated to the client's format.
fn finish_buffered(
    status: u16,
    headers: http::HeaderMap,
    raw: Bytes,
    client_format: ClientFormat,
    _req: &ExecRequest,
) -> Result<ExecResponse> {
    let (mapped, is_error) = envelope_error(status, &raw);
    if is_error {
        let body = if mapped == 502 && is_bare_ack(&raw) {
            Bytes::from(ack_error_body(&raw))
        } else {
            raw
        };
        return Ok(buffered(mapped, headers, body));
    }
    let value: Value = serde_json::from_slice(&raw)
        .map_err(|error| Error::Transport(format!("invalid upstream JSON: {error}")))?;
    let usage = value.get("usage").map(claude::parse_claude_usage);
    let converted = if client_format == ClientFormat::Claude {
        value
    } else {
        claude::translate_claude_response_to_openai(&value)
    };
    let response = buffered(status, headers, serde_json::to_vec(&converted)?);
    if let Some(usage) = usage {
        response.metrics.set_usage(usage);
    }
    Ok(response)
}


#[cfg(test)]
#[path = "zcode_go_test.rs"]
mod go_tests_zcode;
