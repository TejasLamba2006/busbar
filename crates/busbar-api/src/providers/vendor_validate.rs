//! Per-vendor API key validation, ported from Go `validate*.go`.
//!
//! Every probe goes through [`probe_do`] so the matrix can be exercised against a stub transport.

use base64::Engine as _;
use busbar_providers::registry::{AuthScheme, ProviderConfig};
use serde_json::{Map, Value, json};
use sha1::Digest as _;

use super::validate_probe::{Headers, ProbeResult, headers, probe_do};
use crate::ApiState;

const PROBE_MESSAGE: &str = "Hi there, how are you?";
pub(super) const ANTHROPIC_VALIDATION_MODEL: &str = "claude-haiku-4-5-20251001";
const DEEPRELAY_BALANCE_URL: &str = "https://api.deeprelay.ai/v1/billing/balance";
const COMMANDCODE_API_BASE: &str = "https://api.commandcode.ai";
const V1M_PROBE_URL: &str = "https://v1m.ir/v1/systemone";
const V1M_PROBE_MODEL: &str = "rev-latest";
const NACE_PROBE_URL: &str = "https://console.nace.ai/v1/systemone";
const NACE_PROBE_MODEL: &str = "drex-max";
const KIMI_PLATFORM_MODELS_URL: &str = "https://api.moonshot.ai/v1/models";
const NOUS_CHAT_URL: &str = "https://inference-api.nousresearch.com/v1/chat/completions";
const NOUS_VALIDATION_MODEL: &str = "poolside/laguna-xs-2.1:free";
const GROK_WEB_UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/136.0.0.0 Safari/537.36";
const GEMINI_WEB_UA: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/150.0.0.0 Safari/537.36";
const GEMINI_WEB_ORIGIN: &str = "https://gemini.google.com";
const DEEPSEEK_USERS_CURRENT_URL: &str = "https://chat.deepseek.com/api/v0/users/current";
const DEEPSEEK_AUTH_FAILED_CODE: i64 = 40003;
const QODER_UA: &str = "qodercli/1.0.0";

const GEMINI_WEB_STALE_ADVICE: &str = "gemini.google.com refused this cookie — re-copy the whole cookie header (__Secure-1PSID, SAPISID and __Secure-1PSIDTS when present) from a signed-in gemini.google.com tab";
const GEMINI_WEB_UNSIGNED_ADVICE: &str = "this cookie carries no __Secure-1PSIDTS, so gemini.google.com answers it as an anonymous visitor and the session reaches one model only — copy the whole cookie header of the signed-in tab, including __Secure-1PSIDTS";

/// Result of a key probe. `supported == false` means this backend cannot probe the provider.
#[derive(Default, Debug)]
pub(super) struct Outcome {
    pub valid: bool,
    pub supported: bool,
    pub message: String,
}

impl Outcome {
    fn ok() -> Self {
        Self {
            valid: true,
            supported: true,
            message: String::new(),
        }
    }
    fn fail(message: impl Into<String>) -> Self {
        Self {
            valid: false,
            supported: true,
            message: message.into(),
        }
    }
    fn unsupported() -> Self {
        Self::default()
    }
    fn from_status_not_auth(status: u16) -> Self {
        Self {
            valid: status != 401 && status != 403,
            supported: true,
            message: String::new(),
        }
    }
}

fn is_auth_status(status: u16) -> bool {
    status == 401 || status == 403
}

fn is_success(status: u16) -> bool {
    (200..300).contains(&status)
}

/// First non-blank string among `keys`, trimmed (Go `psdStr`).
pub(super) fn psd_str(psd: &Map<String, Value>, keys: &[&str]) -> String {
    keys.iter()
        .filter_map(|key| psd.get(*key).and_then(Value::as_str))
        .map(str::trim)
        .find(|value| !value.is_empty())
        .unwrap_or_default()
        .to_owned()
}

fn auth_headers(cfg: &ProviderConfig, api_key: &str) -> Headers {
    let mut out: Headers = cfg
        .static_headers
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect();
    let header = cfg.auth_header.unwrap_or("Authorization");
    let value = match cfg.auth_scheme {
        Some(AuthScheme::Raw) => api_key.to_owned(),
        _ => format!("Bearer {api_key}"),
    };
    out.insert(header.to_owned(), value);
    out
}

pub(super) fn validate_models_url(base_url: &str) -> String {
    let url = base_url.trim().trim_end_matches('/');
    if let Some(prefix) = url.strip_suffix("/chat/completions") {
        return format!("{prefix}/models");
    }
    if let Some(prefix) = url.strip_suffix("/chatbot") {
        return format!("{prefix}/models");
    }
    url.to_owned()
}

fn default_model(provider: &str) -> &'static str {
    busbar_providers::models::provider_models_for(provider)
        .and_then(|models| models.first())
        .map_or("test", String::as_str)
}

fn json_bytes(value: &Value) -> Option<Vec<u8>> {
    serde_json::to_vec(value).ok()
}

fn chat_probe_payload(model: &str, max_tokens_first: bool) -> Option<Vec<u8>> {
    let messages = json!([{"role":"user","content":PROBE_MESSAGE}]);
    json_bytes(&if max_tokens_first {
        json!({"model":model,"max_tokens":1,"messages":messages})
    } else {
        json!({"model":model,"messages":messages,"max_tokens":1})
    })
}

/// Go `probeProviderErrorMessage`: the provider's own error text, else the trimmed body.
pub(super) fn provider_error_message(body: &[u8], fallback: &str) -> String {
    if body.is_empty() {
        return fallback.to_owned();
    }
    if let Ok(Value::Object(parsed)) = serde_json::from_slice::<Value>(body) {
        let text = |value: Option<&Value>| {
            value
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_owned)
        };
        if let Some(message) = text(parsed.get("error").and_then(|error| error.get("message"))) {
            return message;
        }
        if let Some(message) = text(parsed.get("message")) {
            return message;
        }
        if let Some(message) = text(parsed.get("detail").and_then(|detail| detail.get("message"))) {
            return message;
        }
        if let Some(message) = text(parsed.get("error")) {
            return message;
        }
    }
    let trimmed = String::from_utf8_lossy(body).trim().to_owned();
    if trimmed.is_empty() {
        fallback.to_owned()
    } else {
        redact_appeal_urls(&trimmed)
    }
}

fn redact_appeal_urls(text: &str) -> String {
    static APPEAL: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r#"(?i)https:(?:\\/\\/|//)(?:accounts\.google\.com|forms\.gle|docs\.google\.com(?:/|\\/)forms)(?:/|\\/)[^\s"<>]*"#,
        )
        .expect("appeal regex")
    });
    APPEAL.replace_all(text, "[verification-url]").into_owned()
}

/// Reads a Cookie-Editor export or passes a plain header through (Go `NormalizeCookieHeaderInput`).
pub(super) fn normalize_cookie_header_input(raw: &str) -> Result<String, String> {
    const SHAPE: &str = "invalid cookie JSON: expected an array of cookie objects or an object with a cookies array";
    let mut stripped = raw.trim();
    for prefix in ["bearer ", "cookie:"] {
        if stripped
            .get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
        {
            stripped = stripped[prefix.len()..].trim();
        }
    }
    if !stripped.starts_with(['[', '{']) {
        return Ok(stripped.to_owned());
    }
    let Ok(parsed) = serde_json::from_str::<Value>(stripped) else {
        return Err(SHAPE.to_owned());
    };
    let entries = match &parsed {
        Value::Array(entries) => entries,
        Value::Object(object) => object
            .get("cookies")
            .and_then(Value::as_array)
            .ok_or_else(|| SHAPE.to_owned())?,
        _ => return Err(SHAPE.to_owned()),
    };
    let mut parts = Vec::with_capacity(entries.len());
    for (index, entry) in entries.iter().enumerate() {
        let Some(object) = entry.as_object() else {
            return Err(format!(
                "invalid cookie JSON at index {index}: expected an object"
            ));
        };
        let Some(name) = object
            .get("name")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
        else {
            return Err(format!(
                "invalid cookie JSON at index {index}: missing required field 'name'"
            ));
        };
        let Some(value) = object.get("value").and_then(Value::as_str) else {
            return Err(format!(
                "invalid cookie JSON at index {index}: missing required field 'value'"
            ));
        };
        parts.push(format!("{name}={value}"));
    }
    Ok(parts.join("; "))
}

pub(super) async fn validate_provider_key(
    state: &ApiState,
    client: &reqwest::Client,
    provider: &str,
    cfg: &ProviderConfig,
    api_key: &str,
    psd: &Map<String, Value>,
) -> Outcome {
    let mut api_key = api_key.to_owned();
    if provider == "gemini-web" {
        match normalize_cookie_header_input(&api_key) {
            Err(message) => return Outcome::fail(message),
            Ok(normalized) if !normalized.is_empty() => api_key = normalized,
            Ok(_) => {}
        }
    }
    let api_key = api_key.as_str();
    if cfg.no_auth {
        if provider == "gemini-web" && !api_key.trim().is_empty() {
            return validate_gemini_web(client, api_key).await;
        }
        if matches!(provider, "opencode" | "opencode-go") {
            return validate_opencode(client, cfg, psd, api_key).await;
        }
        return Outcome::ok();
    }

    match provider {
        "opencode" | "opencode-go" => return validate_opencode(client, cfg, psd, api_key).await,
        "kimi" | "kimi-coding" => {
            // A Moonshot platform key (anything but an sk-kimi- Kimi Code key) is proven on the platform.
            if !api_key.is_empty() && !api_key.starts_with("sk-kimi-") {
                let probe = probe_do(
                    client,
                    "GET",
                    KIMI_PLATFORM_MODELS_URL,
                    headers([
                        ("Authorization", &format!("Bearer {api_key}")),
                        ("Accept", "application/json"),
                    ]),
                    None,
                )
                .await;
                return status_outcome(probe, |status| {
                    if is_auth_status(status) {
                        Some("Invalid API key".to_owned())
                    } else if !is_success(status) {
                        Some(format!("Moonshot platform error ({status})"))
                    } else {
                        None
                    }
                });
            }
            return validate_generic(client, provider, cfg, api_key).await;
        }
        "cloudflare-ai" => return validate_cloudflare_ai(client, api_key, psd).await,
        "azure" => return validate_azure(client, api_key, psd).await,
        "ollama-local" => return validate_ollama_local(client, psd).await,
        "gemini" => {
            let url = format!("https://generativelanguage.googleapis.com/v1/models?key={api_key}");
            return match probe_do(client, "GET", &url, Headers::new(), None).await {
                Err(message) => Outcome::fail(message),
                Ok((status, _)) => Outcome {
                    valid: status == 200,
                    supported: true,
                    message: String::new(),
                },
            };
        }
        "xiaomi-tokenplan" => return validate_xiaomi_tokenplan(client, api_key, psd).await,
        "grok-web" => return validate_grok_web(client, api_key).await,
        "uc-web" => {
            let (valid, message) =
                crate::media::images::uc_web_session::validate_cookie(state, api_key).await;
            return Outcome {
                valid,
                supported: true,
                message,
            };
        }
        "perplexity-web" => return validate_perplexity_web(client, api_key).await,
        "deepseek-web" => return validate_deepseek_web(client, api_key, psd).await,
        "gemini-web" => return validate_gemini_web(client, api_key).await,
        "qoder" | "qoder-cn" | "qoder-team" => {
            return validate_qoder(client, provider, api_key, psd).await;
        }
        "runcrate" => {
            return validate_balance(
                client,
                cfg,
                api_key,
                "https://www.runcrate.ai/api/v1/billing/balance",
                "Runcrate API error",
            )
            .await;
        }
        "deeprelay" => {
            // The wallet endpoint proves the key and the billing:read scope without spending a token.
            return validate_balance(
                client,
                cfg,
                api_key,
                DEEPRELAY_BALANCE_URL,
                "DeepRelay API error",
            )
            .await;
        }
        "desearch" => {
            return validate_balance(
                client,
                cfg,
                api_key,
                "https://api.desearch.ai/desearch/balance",
                "Desearch API error",
            )
            .await;
        }
        "v1m" => {
            return validate_system_one_lane(client, api_key, V1M_PROBE_URL, V1M_PROBE_MODEL).await;
        }
        "nace" => {
            return validate_system_one_lane(client, api_key, NACE_PROBE_URL, NACE_PROBE_MODEL)
                .await;
        }
        "commandcode" | "commandcode-go" | "commandcode-goat" => {
            // whoami proves the user_... key without spending credits on either lane.
            let url = format!(
                "{}/alpha/whoami?limits=1",
                COMMANDCODE_API_BASE.trim_end_matches('/')
            );
            return validate_balance(client, cfg, api_key, &url, "Command Code API error").await;
        }
        "bedrock" | "bedrock-xai" => {
            let (valid, message) = bedrock_probe(client, api_key, psd).await;
            return Outcome {
                valid,
                supported: true,
                message,
            };
        }
        "elevenlabs" | "sarvam" | "smallest" | "soniox" => {
            return validate_speech(client, provider, cfg, api_key, psd).await;
        }
        "nous" => return validate_nous(client, api_key).await,
        "fal-ai" => {
            // fal authenticates with "Key <key>", not the registry's bearer scheme.
            let probe = probe_do(
                client,
                "GET",
                "https://api.fal.ai/v1/models?limit=1",
                headers([("Authorization", &format!("Key {api_key}"))]),
                None,
            )
            .await;
            return status_outcome(probe, |status| {
                if is_auth_status(status) {
                    Some("Invalid API key".to_owned())
                } else if !is_success(status) {
                    Some(format!("Unable to verify API key (Fal returned {status})"))
                } else {
                    None
                }
            });
        }
        "wellflow" => {
            // /v1/models is public, so only a chat request, here to a free model, can tell a bad key.
            let Some(url) = cfg.base_url else {
                return Outcome::unsupported();
            };
            let mut request_headers = auth_headers(cfg, api_key);
            request_headers.insert("Content-Type".into(), "application/json".into());
            let payload = chat_probe_payload("deepseek-v4.1-flash-1017-free", false);
            let probe = probe_do(client, "POST", url, request_headers, payload).await;
            return status_outcome(probe, |status| {
                (status == 401).then(|| "Invalid API key".to_owned())
            });
        }
        "synthetic" => {
            // /openai/v1/models is public, so the quota endpoint is the one that can tell a bad key.
            let probe = probe_do(
                client,
                "GET",
                "https://api.synthetic.new/v2/quotas",
                headers([
                    ("Authorization", &format!("Bearer {api_key}")),
                    ("Accept", "application/json"),
                ]),
                None,
            )
            .await;
            return status_outcome(probe, |status| {
                if is_auth_status(status) {
                    Some("Invalid API key".to_owned())
                } else if !is_success(status) {
                    Some(format!(
                        "Unable to verify API key (Synthetic returned {status})"
                    ))
                } else {
                    None
                }
            });
        }
        _ => {}
    }

    if is_anthropic_probe(cfg) {
        return validate_anthropic_style(client, provider, cfg, api_key).await;
    }
    validate_generic(client, provider, cfg, api_key).await
}

/// `Some(message)` from `classify` is a failure; `None` is a valid key; a transport error is a failure.
fn status_outcome(probe: ProbeResult, classify: impl Fn(u16) -> Option<String>) -> Outcome {
    match probe {
        Err(message) => Outcome::fail(message),
        Ok((status, _)) => classify(status).map_or_else(Outcome::ok, Outcome::fail),
    }
}

async fn validate_balance(
    client: &reqwest::Client,
    cfg: &ProviderConfig,
    api_key: &str,
    url: &str,
    api_error_prefix: &str,
) -> Outcome {
    let mut request_headers = auth_headers(cfg, api_key);
    request_headers.insert("Accept".into(), "application/json".into());
    let probe = probe_do(client, "GET", url, request_headers, None).await;
    status_outcome(probe, |status| {
        if is_auth_status(status) {
            Some("Invalid API key".to_owned())
        } else if !is_success(status) {
            Some(format!("{api_error_prefix} ({status})"))
        } else {
            None
        }
    })
}

fn is_anthropic_probe(cfg: &ProviderConfig) -> bool {
    cfg.auth_header == Some("x-api-key")
        || cfg
            .base_url
            .is_some_and(|url| url.trim_end_matches('/').ends_with("/messages"))
}

async fn validate_anthropic_style(
    client: &reqwest::Client,
    provider: &str,
    cfg: &ProviderConfig,
    api_key: &str,
) -> Outcome {
    let url = cfg.base_url.unwrap_or_default().trim();
    if url.is_empty() {
        return Outcome::unsupported();
    }
    let payload = json_bytes(&json!({
        "model": default_model(provider),
        "max_tokens": 1,
        "messages": [{"role":"user","content":PROBE_MESSAGE}],
    }));
    let mut request_headers = auth_headers(cfg, api_key);
    request_headers.insert("anthropic-version".into(), "2023-06-01".into());
    request_headers.insert("content-type".into(), "application/json".into());
    // 400/529 still prove the key was accepted; only 401/403 mean a bad key.
    match probe_do(client, "POST", url, request_headers, payload).await {
        Err(message) => Outcome::fail(message),
        Ok((status, _)) => Outcome::from_status_not_auth(status),
    }
}

async fn validate_generic(
    client: &reqwest::Client,
    provider: &str,
    cfg: &ProviderConfig,
    api_key: &str,
) -> Outcome {
    let Some(base_url) = cfg.base_url.filter(|url| !url.is_empty()) else {
        return Outcome::unsupported();
    };
    let mut request_headers = auth_headers(cfg, api_key);
    request_headers.insert("Content-Type".into(), "application/json".into());
    match probe_do(
        client,
        "GET",
        &validate_models_url(base_url),
        request_headers.clone(),
        None,
    )
    .await
    {
        Err(message) => return Outcome::fail(message),
        Ok((status, _)) if is_auth_status(status) => {
            return Outcome {
                valid: false,
                supported: true,
                message: String::new(),
            };
        }
        Ok((status, _)) if is_success(status) => return Outcome::ok(),
        Ok(_) => {}
    }
    // Ambiguous /models answer (404, 405, 429...): fall back to a chat probe.
    let payload = chat_probe_payload(default_model(provider), false);
    match probe_do(client, "POST", base_url, request_headers, payload).await {
        Err(message) => Outcome::fail(message),
        Ok((status, _)) => Outcome::from_status_not_auth(status),
    }
}

/// Asks each speech provider something free that a wrong key cannot get. Sarvam's model list and
/// Smallest's voice list are public, so those two are asked with an empty or tiny request.
async fn validate_speech(
    client: &reqwest::Client,
    provider: &str,
    cfg: &ProviderConfig,
    api_key: &str,
    psd: &Map<String, Value>,
) -> Outcome {
    let root = crate::media::speech_vendors::root(provider, &Value::Object(psd.clone()));
    let mut request_headers = if provider == "sarvam" {
        headers([("api-subscription-key", api_key)])
    } else {
        auth_headers(cfg, api_key)
    };
    request_headers.insert("Content-Type".into(), "application/json".into());
    let (method, path, payload) = match provider {
        "sarvam" => ("POST", "/text-lid", json_bytes(&json!({"input": "namaste"}))),
        "smallest" => ("POST", "/waves/v1/tts", json_bytes(&json!({"text": "", "voice_id": "meher"}))),
        _ => ("GET", "/v1/models", None),
    };
    match probe_do(client, method, &format!("{root}{path}"), request_headers, payload).await {
        Err(message) => Outcome::fail(message),
        // An ElevenLabs key may be good for speech only; then it says which permission it lacks.
        Ok((status, body)) if is_auth_status(status) && !String::from_utf8_lossy(&body).contains("missing_permissions") => {
            Outcome::fail(provider_error_message(&body, "Invalid API key"))
        }
        Ok((status, _)) if status >= 500 => Outcome::fail(format!("{provider} could not check the key ({status})")),
        Ok(_) => Outcome::ok(),
    }
}

async fn validate_nous(client: &reqwest::Client, api_key: &str) -> Outcome {
    let payload = json_bytes(&json!({
        "model": NOUS_VALIDATION_MODEL,
        "messages": [{"role":"user","content":PROBE_MESSAGE}],
        "max_tokens": 1,
        "stream": false,
    }));
    let probe = probe_do(
        client,
        "POST",
        NOUS_CHAT_URL,
        headers([
            ("Authorization", &format!("Bearer {api_key}")),
            ("Content-Type", "application/json"),
        ]),
        payload,
    )
    .await;
    status_outcome(probe, |status| {
        (!busbar_providers::nous::is_nous_api_key_accepted(status))
            .then(|| busbar_providers::nous::nous_api_key_validation_error(status))
    })
}

async fn validate_cloudflare_ai(
    client: &reqwest::Client,
    api_key: &str,
    psd: &Map<String, Value>,
) -> Outcome {
    let mut account = psd_str(psd, &["accountId"]);
    if account.is_empty() {
        account = std::env::var("CLOUDFLARE_ACCOUNT_ID").unwrap_or_default();
    }
    if account.is_empty() {
        return Outcome::fail("Missing Account ID");
    }
    let url =
        format!("https://api.cloudflare.com/client/v4/accounts/{account}/ai/v1/chat/completions");
    let probe = probe_do(
        client,
        "POST",
        &url,
        headers([
            ("Authorization", &format!("Bearer {api_key}")),
            ("Content-Type", "application/json"),
        ]),
        chat_probe_payload(default_model("cloudflare-ai"), false),
    )
    .await;
    match probe {
        Err(message) => Outcome::fail(message),
        Ok((status, _)) if is_auth_status(status) || status == 404 => {
            Outcome::fail("Invalid API token or Account ID")
        }
        Ok(_) => Outcome::ok(),
    }
}

async fn validate_system_one_lane(
    client: &reqwest::Client,
    api_key: &str,
    url: &str,
    model: &str,
) -> Outcome {
    // One single-token noul evaluation: the cheapest call the protocol offers.
    let payload = json_bytes(&json!({
        "model": model,
        "state": "probe",
        "questions": {"probe": {"type": "noul"}},
    }));
    match probe_do(
        client,
        "POST",
        url,
        headers([
            ("Authorization", &format!("Bearer {api_key}")),
            ("Content-Type", "application/json"),
        ]),
        payload,
    )
    .await
    {
        Err(message) => Outcome::fail(message),
        Ok((status, _)) => Outcome::from_status_not_auth(status),
    }
}

async fn validate_azure(
    client: &reqwest::Client,
    api_key: &str,
    psd: &Map<String, Value>,
) -> Outcome {
    let endpoint = psd_str(psd, &["azureEndpoint"]);
    let endpoint = endpoint.trim_end_matches('/');
    let mut deployment = psd_str(psd, &["deployment"]);
    if deployment.is_empty() {
        deployment = "gpt-4".into();
    }
    let mut api_version = psd_str(psd, &["apiVersion"]);
    if api_version.is_empty() {
        api_version = "2024-10-01-preview".into();
    }
    if endpoint.is_empty() {
        return Outcome::fail("Invalid API key or Azure configuration");
    }
    let mut request_headers = headers([("api-key", api_key), ("Content-Type", "application/json")]);
    let organization = psd_str(psd, &["organization"]);
    if !organization.is_empty() {
        request_headers.insert("OpenAI-Organization".into(), organization);
    }
    let payload = json_bytes(&json!({
        "messages": [{"role":"user","content":PROBE_MESSAGE}],
        "max_tokens": 1,
    }));
    let url = format!(
        "{endpoint}/openai/deployments/{deployment}/chat/completions?api-version={api_version}"
    );
    match probe_do(client, "POST", &url, request_headers, payload).await {
        Err(message) => Outcome::fail(message),
        Ok((status, _)) if is_auth_status(status) => {
            Outcome::fail("Invalid API key or Azure configuration")
        }
        Ok(_) => Outcome::ok(),
    }
}

async fn validate_opencode(
    client: &reqwest::Client,
    cfg: &ProviderConfig,
    psd: &Map<String, Value>,
    api_key: &str,
) -> Outcome {
    let mut model = "deepseek-v4.1-flash-free".to_owned();
    let configured = psd_str(psd, &["defaultModel"]);
    let configured = if configured.is_empty() {
        psd_str(psd, &["assignedModel"])
    } else {
        configured
    };
    if !configured.is_empty() {
        model = configured;
    }
    let model = model.strip_prefix("oc/").unwrap_or(&model);
    let model = model.strip_prefix("opencode/").unwrap_or(model).to_owned();
    let payload = json_bytes(&json!({
        "model": model,
        "messages": [{"role":"user","content":PROBE_MESSAGE}],
        "stream": true,
        "max_tokens": 1,
    }));
    let auth_key = if api_key.trim().is_empty() {
        "public"
    } else {
        api_key
    };
    let digest = hex::encode(sha2::Sha256::digest(api_key.as_bytes()));
    let session = format!("validate-{}", &digest[..16]);
    let url = cfg
        .base_url
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .unwrap_or("https://opencode.ai/inference/openai/v1/chat/completions");
    match probe_do(
        client,
        "POST",
        url,
        headers([
            ("Authorization", &format!("Bearer {auth_key}")),
            ("x-opencode-client", "cli"),
            ("x-opencode-session", &session),
            ("User-Agent", "opencode/latest/2.6.4/cli"),
            ("Content-Type", "application/json"),
        ]),
        payload,
    )
    .await
    {
        Err(message) => Outcome::fail(message),
        Ok((200, _)) => Outcome::ok(),
        Ok((status, body)) => Outcome::fail(provider_error_message(
            &body,
            &format!("OpenCode API error ({status})"),
        )),
    }
}

async fn validate_ollama_local(client: &reqwest::Client, psd: &Map<String, Value>) -> Outcome {
    let mut host = psd_str(psd, &["baseUrl"]).trim_end_matches('/').to_owned();
    if host.is_empty() {
        host = "http://localhost:11434".into();
    }
    match probe_do(
        client,
        "GET",
        &format!("{host}/api/tags"),
        Headers::new(),
        None,
    )
    .await
    {
        Err(message) => Outcome::fail(message),
        Ok((200, _)) => Outcome::ok(),
        Ok(_) => Outcome::fail(format!("Could not reach Ollama at {host}")),
    }
}

async fn validate_xiaomi_tokenplan(
    client: &reqwest::Client,
    api_key: &str,
    psd: &Map<String, Value>,
) -> Outcome {
    let base = match psd_str(psd, &["region"]).as_str() {
        "cn" => "https://token-plan-cn.xiaomimimo.com/v1",
        "ams" => "https://token-plan-ams.xiaomimimo.com/v1",
        _ => "https://token-plan-sgp.xiaomimimo.com/v1",
    };
    match probe_do(
        client,
        "GET",
        &format!("{base}/models"),
        headers([("Authorization", &format!("Bearer {api_key}"))]),
        None,
    )
    .await
    {
        Err(message) => Outcome::fail(message),
        // /models answers 403 for valid keys without list permission: only 401 is fatal.
        Ok((status, _)) => Outcome {
            valid: status != 401,
            supported: true,
            message: String::new(),
        },
    }
}

async fn validate_grok_web(client: &reqwest::Client, api_key: &str) -> Outcome {
    let token = api_key.trim();
    let token = token.strip_prefix("sso=").unwrap_or(token);
    let trace_id = uuid::Uuid::new_v4().simple().to_string();
    let span_id = &uuid::Uuid::new_v4().simple().to_string()[..16];
    let statsig = base64::engine::general_purpose::STANDARD
        .encode("e:TypeError: Cannot read properties of null (reading 'children')");
    let payload = json_bytes(&json!({
        "temporary": true,
        "modelName": "grok-4",
        "modelMode": "MODEL_MODE_GROK_4",
        "message": "ping",
        "fileAttachments": [],
        "imageAttachments": [],
        "disableSearch": false,
        "enableImageGeneration": false,
        "returnImageBytes": false,
        "returnRawGrokInXaiRequest": false,
        "enableImageStreaming": false,
        "imageGenerationCount": 0,
        "forceConcise": false,
        "toolOverrides": {},
        "enableSideBySide": true,
        "sendFinalMetadata": true,
        "isReasoning": false,
        "disableTextFollowUps": true,
        "disableMemory": true,
        "forceSideBySide": false,
        "isAsyncChat": false,
        "disableSelfHarmShortCircuit": false,
    }));
    let request_headers = headers([
        ("Accept", "*/*"),
        ("Accept-Encoding", "gzip, deflate"),
        ("Accept-Language", "en-US,en;q=0.9"),
        ("Cache-Control", "no-cache"),
        ("Content-Type", "application/json"),
        ("Cookie", &format!("sso={token}")),
        ("Origin", "https://grok.com"),
        ("Pragma", "no-cache"),
        ("Referer", "https://grok.com/"),
        (
            "Sec-Ch-Ua",
            r#""Google Chrome";v="136", "Chromium";v="136", "Not(A:Brand";v="24""#,
        ),
        ("Sec-Ch-Ua-Mobile", "?0"),
        ("Sec-Ch-Ua-Platform", r#""macOS""#),
        ("Sec-Fetch-Dest", "empty"),
        ("Sec-Fetch-Mode", "cors"),
        ("Sec-Fetch-Site", "same-origin"),
        ("User-Agent", GROK_WEB_UA),
        ("x-statsig-id", &statsig),
        ("x-xai-request-id", &uuid::Uuid::new_v4().to_string()),
        ("traceparent", &format!("00-{trace_id}-{span_id}-00")),
    ]);
    match probe_do(
        client,
        "POST",
        "https://grok.com/rest/app-chat/conversations/new",
        request_headers,
        payload,
    )
    .await
    {
        Err(message) => Outcome::fail(message),
        // Any non-401/403 answer (200, 400, 429) means the cookie was accepted.
        Ok((status, _)) if is_auth_status(status) => {
            Outcome::fail("Invalid SSO cookie — re-paste from grok.com DevTools → Cookies → sso")
        }
        Ok(_) => Outcome::ok(),
    }
}

async fn validate_perplexity_web(client: &reqwest::Client, api_key: &str) -> Outcome {
    const COOKIE: &str = "__Secure-next-auth.session-token";
    let token = api_key.trim();
    let token = token.strip_prefix(&format!("{COOKIE}=")).unwrap_or(token);
    let payload = json_bytes(&json!({
        "query_str": "ping",
        "params": {
            "query_str": "ping",
            "search_focus": "internet",
            "mode": "concise",
            "model_preference": "pplx_pro",
            "sources": ["web"],
            "attachments": [],
            "frontend_uuid": uuid::Uuid::new_v4().to_string(),
            "frontend_context_uuid": uuid::Uuid::new_v4().to_string(),
            "version": "2.18",
            "language": "en-US",
            "timezone": std::env::var("TZ").unwrap_or_else(|_| "UTC".into()),
            "search_recency_filter": null,
            "is_incognito": true,
            "use_schematized_api": true,
            "last_backend_uuid": null,
        },
    }));
    match probe_do(
        client,
        "POST",
        "https://www.perplexity.ai/rest/sse/perplexity_ask",
        headers([
            ("Content-Type", "application/json"),
            ("Accept", "text/event-stream"),
            ("Origin", "https://www.perplexity.ai"),
            ("Referer", "https://www.perplexity.ai/"),
            ("User-Agent", GROK_WEB_UA),
            ("X-App-ApiClient", "default"),
            ("X-App-ApiVersion", "2.18"),
            ("Cookie", &format!("{COOKIE}={token}")),
        ]),
        payload,
    )
    .await
    {
        Err(message) => Outcome::fail(message),
        Ok((status, _)) if is_auth_status(status) => Outcome::fail(
            "Invalid session cookie — re-paste __Secure-next-auth.session-token from perplexity.ai",
        ),
        Ok(_) => Outcome::ok(),
    }
}

/// A pasted userToken, or the `{"value": ...}` wrapper localStorage hands out.
fn deepseek_user_token(raw: &str) -> String {
    let token = raw.trim();
    if let Ok(Value::Object(wrapper)) = serde_json::from_str::<Value>(token)
        && let Some(value) = wrapper
            .get("value")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
    {
        return value.trim().to_owned();
    }
    token.to_owned()
}

/// Account-level refusal carried in an HTTP 200 body (Go `deepSeekEnforcementFromBody`).
fn deepseek_enforcement(body: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(body);
    let envelope: Value = serde_json::from_str(text.trim()).ok()?;
    let data = envelope.get("data");
    let biz_code = data
        .and_then(|data| data.get("biz_code"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let biz_msg = data
        .and_then(|data| data.get("biz_msg"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let biz_data = data.and_then(|data| data.get("biz_data"));
    let is_muted = biz_data
        .and_then(|data| data.get("is_muted"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let mute_until = biz_data
        .and_then(|data| data.get("mute_until"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    if biz_code == 5 || is_muted == 1 || biz_msg.to_lowercase().contains("mute") {
        let message = if biz_msg.is_empty() {
            "account is muted by the upstream"
        } else {
            biz_msg
        };
        if mute_until > 0.0 {
            let until = chrono::DateTime::from_timestamp(mute_until as i64, 0)?;
            if until > chrono::Utc::now() {
                return Some(format!(
                    "{message} until {}",
                    until.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
                ));
            }
            return Some(message.to_owned());
        }
        return Some(format!("{message} (no release time given)"));
    }
    let code = envelope.get("code").and_then(Value::as_i64).unwrap_or(0);
    let msg = envelope
        .get("msg")
        .and_then(Value::as_str)
        .unwrap_or_default();
    match code {
        0 | 40003 | 40002 => None,
        40006 => Some(format!("the upstream refused the request body: {msg}")),
        40012 => Some(format!("the upstream refused this account: {msg}")),
        40029 => Some(format!("the upstream refused this address: {msg}")),
        50006 => Some(format!("the upstream muted this account: {msg}")),
        code => Some(format!("upstream refused the turn (code {code}): {msg}")),
    }
}

async fn validate_deepseek_web(
    client: &reqwest::Client,
    api_key: &str,
    psd: &Map<String, Value>,
) -> Outcome {
    const STALE: &str =
        "userToken is invalid or expired — get a fresh one from chat.deepseek.com localStorage";
    let token = deepseek_user_token(api_key);
    if token.is_empty() {
        return Outcome::fail(
            "Missing userToken — paste the value from chat.deepseek.com DevTools → Application → Local Storage → userToken",
        );
    }
    // The executor's chat-call fingerprint: no x-client-* block, no client hints, no Origin on a GET.
    let mut request_headers = busbar_executor::deepseek_web_probe_headers();
    request_headers.insert("authorization".into(), format!("Bearer {token}"));
    if let Some(cookie) = psd
        .get("deepSeekCookie")
        .and_then(Value::as_str)
        .filter(|cookie| !cookie.trim().is_empty())
    {
        match normalize_cookie_header_input(cookie) {
            Ok(normalized) => {
                request_headers.insert("cookie".into(), normalized);
            }
            Err(message) => return Outcome::fail(message),
        }
    }
    let (status, body) = match probe_do(
        client,
        "GET",
        DEEPSEEK_USERS_CURRENT_URL,
        request_headers,
        None,
    )
    .await
    {
        Err(message) => return Outcome::fail(message),
        Ok(result) => result,
    };
    if is_auth_status(status) {
        return Outcome::fail(STALE);
    }
    if status != 200 {
        return Outcome::fail(format!(
            "chat.deepseek.com returned HTTP {}",
            status_text(status)
        ));
    }
    if let Some(enforcement) = deepseek_enforcement(&body) {
        return Outcome::fail(format!(
            "chat.deepseek.com refused this account: {enforcement}"
        ));
    }
    // This API reports an auth failure as HTTP 200 with a code in the body.
    let envelope: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let code = envelope.get("code").and_then(Value::as_i64).unwrap_or(0);
    if code == DEEPSEEK_AUTH_FAILED_CODE {
        return Outcome::fail(STALE);
    }
    if code != 0 {
        let msg = envelope
            .get("msg")
            .and_then(Value::as_str)
            .unwrap_or_default();
        return Outcome::fail(format!("chat.deepseek.com rejected the credential: {msg}"));
    }
    let data = envelope.get("data");
    let has_token = data
        .and_then(|data| data.pointer("/biz_data/token"))
        .or_else(|| data.and_then(|data| data.get("token")))
        .and_then(Value::as_str)
        .is_some_and(|token| !token.is_empty());
    if !has_token {
        return Outcome::fail("chat.deepseek.com returned no access token for this userToken");
    }
    Outcome::ok()
}

/// Go `http.StatusText` for the statuses a probe can plausibly meet.
fn status_text(status: u16) -> String {
    reqwest::StatusCode::from_u16(status)
        .ok()
        .and_then(|status| status.canonical_reason())
        .map_or_else(String::new, str::to_owned)
}

fn cookie_value(header: &str, name: &str) -> String {
    header
        .split(';')
        .filter_map(|part| part.split_once('='))
        .find(|(key, _)| key.trim().eq_ignore_ascii_case(name))
        .map(|(_, value)| value.trim().to_owned())
        .unwrap_or_default()
}

/// Renders a pasted Gemini Web credential as a Cookie header (Go `geminiWebCookieHeader`).
fn gemini_web_cookie_header(api_key: &str) -> String {
    let raw = api_key.trim();
    if raw.is_empty() || matches!(raw, "anonymous" | "public") {
        return String::new();
    }
    if raw.starts_with(['[', '{'])
        && let Ok(Value::Array(entries)) = serde_json::from_str::<Value>(raw)
    {
        let parts: Vec<String> = entries
            .iter()
            .filter_map(|entry| {
                let name = entry
                    .get("name")?
                    .as_str()
                    .filter(|name| !name.is_empty())?;
                Some(format!(
                    "{name}={}",
                    entry
                        .get("value")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                ))
            })
            .collect();
        if !parts.is_empty() {
            return parts.join("; ");
        }
    }
    if raw.contains('=') {
        raw.to_owned()
    } else {
        format!("__Secure-1PSID={raw}")
    }
}

fn gemini_web_authorization(cookie: &str) -> String {
    let sapisid = cookie_value(cookie, "SAPISID");
    if sapisid.is_empty() {
        return String::new();
    }
    let seconds = chrono::Utc::now().timestamp();
    let digest = sha1::Sha1::digest(format!("{seconds} {sapisid} {GEMINI_WEB_ORIGIN}").as_bytes());
    format!("SAPISIDHASH {seconds}_{}", hex::encode(digest))
}

async fn validate_gemini_web(client: &reqwest::Client, api_key: &str) -> Outcome {
    let cookie = gemini_web_cookie_header(api_key);
    if cookie.trim().is_empty() {
        return Outcome {
            valid: true,
            supported: true,
            message: "No cookie configured — gemini-web still works, an anonymous session reaches one model. Paste the cookie header of a signed-in gemini.google.com tab to reach the others.".into(),
        };
    }
    let rpc = r#"[[["otAQ7b","[]",null,"generic"]]]"#;
    let mut request_headers = headers([
        (
            "Content-Type",
            "application/x-www-form-urlencoded;charset=UTF-8",
        ),
        ("Cookie", &cookie),
        ("Origin", GEMINI_WEB_ORIGIN),
        ("Referer", "https://gemini.google.com/app"),
        ("X-Same-Domain", "1"),
        ("User-Agent", GEMINI_WEB_UA),
    ]);
    let authorization = gemini_web_authorization(&cookie);
    if !authorization.is_empty() {
        request_headers.insert("Authorization".into(), authorization);
    }
    let form: String = url::form_urlencoded::byte_serialize(rpc.as_bytes()).collect();
    let (status, response) = match probe_do(
        client,
        "POST",
        "https://gemini.google.com/_/BardChatUi/data/batchexecute?rpcids=otAQ7b&source-path=%2Fapp&hl=en&rt=c",
        request_headers,
        Some(format!("f.req={form}").into_bytes()),
    )
    .await
    {
        Err(message) => return Outcome::fail(message),
        Ok(result) => result,
    };
    if is_auth_status(status) {
        return Outcome::fail(GEMINI_WEB_STALE_ADVICE);
    }
    if status != 200 {
        return Outcome::fail(format!(
            "gemini.google.com returned HTTP {}",
            status_text(status)
        ));
    }
    // The site reports a rejected session inside an HTTP-200 body; a usable one gets a registry back.
    if !response.windows(6).any(|window| window == b"wrb.fr") {
        return Outcome::fail(GEMINI_WEB_STALE_ADVICE);
    }
    // Without __Secure-1PSIDTS the session is answered as an anonymous visitor's.
    if cookie_value(&cookie, "__Secure-1PSIDTS").is_empty() {
        return Outcome::fail(GEMINI_WEB_UNSIGNED_ADVICE);
    }
    Outcome::ok()
}

async fn validate_qoder(
    client: &reqwest::Client,
    provider: &str,
    api_key: &str,
    psd: &Map<String, Value>,
) -> Outcome {
    use busbar_executor::{qoder_cosy, qoder_endpoints};

    let region = qoder_endpoints::region(provider, "");
    let (exchange_url, userinfo_url, model_list_url) = qoder_endpoints::endpoints(region);
    let mut token = api_key.trim().to_owned();
    if token.is_empty() {
        token = psd_str(psd, &["accessToken"]);
    }
    if token.is_empty() {
        return Outcome::fail("Qoder credential is empty");
    }
    let mut user_id = psd_str(psd, &["userId", "user_id", "id"]);

    if qoder_cosy::is_qoder_pat(&token) {
        // A PAT cannot sign COSY requests: exchange it for a job token first.
        let exchange = probe_do(
            client,
            "POST",
            exchange_url,
            headers([
                ("Content-Type", "application/json"),
                ("Accept", "application/json"),
                ("User-Agent", QODER_UA),
                ("Cosy-Version", "1.0.0"),
                ("Cosy-ClientType", "5"),
            ]),
            json_bytes(&json!({"personal_token": token})),
        )
        .await;
        let job_token = match exchange {
            Err(error) => return Outcome::fail(format!("qoder PAT exchange failed: {error}")),
            Ok((status, body)) if !is_success(status) => {
                let text: String = String::from_utf8_lossy(&body).chars().take(200).collect();
                return Outcome::fail(format!("qoder PAT exchange failed: {status} {text}"));
            }
            Ok((_, body)) => match serde_json::from_slice::<Value>(&body) {
                Err(_) => return Outcome::fail("qoder PAT exchange returned non-JSON"),
                Ok(value) => value
                    .get("token")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|token| !token.is_empty())
                    .map(str::to_owned),
            },
        };
        let Some(job_token) = job_token else {
            return Outcome::fail("qoder PAT exchange returned no job token");
        };
        token = job_token;
        if user_id.is_empty()
            && let Ok((status, body)) = probe_do(
                client,
                "GET",
                userinfo_url,
                headers([
                    ("Authorization", &format!("Bearer {token}")),
                    ("Accept", "application/json"),
                    ("User-Agent", QODER_UA),
                ]),
                None,
            )
            .await
            && is_success(status)
            && let Ok(info) = serde_json::from_slice::<Value>(&body)
        {
            user_id = ["id", "userId", "user_id"]
                .iter()
                .filter_map(|key| info.get(*key).and_then(Value::as_str))
                .map(str::trim)
                .find(|value| !value.is_empty())
                .unwrap_or_default()
                .to_owned();
        }
    }
    if user_id.is_empty() {
        return Outcome::fail("Qoder user ID missing — re-login or paste a PAT");
    }

    // A job token must hit the alt host; api3 answers it 403 "Login expired".
    let model_list_url = if region == qoder_endpoints::Region::Intl && token.starts_with("jt-") {
        "https://api2.qoder.sh/algo/api/v2/model/list"
    } else {
        model_list_url
    };
    let cosy = qoder_cosy::QoderCosyCreds {
        user_id,
        auth_token: token,
        machine_id: psd_str(psd, &["machineId", "machine_id"]),
        ..Default::default()
    };
    let mut request_headers = match qoder_cosy::build_cosy_headers(&[], model_list_url, &cosy, None)
    {
        Ok(cosy_headers) => cosy_headers,
        Err(message) => return Outcome::fail(message),
    };
    request_headers.insert("Accept".into(), "application/json".into());
    request_headers.insert("Accept-Encoding".into(), "identity".into());
    match probe_do(client, "GET", model_list_url, request_headers, None).await {
        Err(message) => Outcome::fail(message),
        Ok((status, _)) if !is_success(status) => {
            Outcome::fail(format!("Qoder model list returned {status}"))
        }
        Ok((_, body)) => {
            let count = serde_json::from_slice::<Value>(&body)
                .ok()
                .and_then(|value| value.get("chat").and_then(Value::as_array).cloned())
                .map_or(0, |entries| {
                    entries
                        .iter()
                        .filter(|entry| {
                            entry
                                .get("key")
                                .and_then(Value::as_str)
                                .is_some_and(|key| !key.is_empty())
                                && entry.get("enable").and_then(Value::as_bool) != Some(false)
                        })
                        .count()
                });
            if count == 0 {
                Outcome::fail("Qoder returned no models for this credential")
            } else {
                Outcome::ok()
            }
        }
    }
}

/// Signed ListFoundationModels call (Go `proxy.BedrockProbe`). AccessDenied still proves the signature.
async fn bedrock_probe(
    client: &reqwest::Client,
    api_key: &str,
    psd: &Map<String, Value>,
) -> (bool, String) {
    let access = match busbar_executor::bedrock_access(api_key, psd).await {
        Ok(access) => access,
        Err(error) => return (false, error.to_string()),
    };
    let endpoint = format!(
        "https://bedrock.{}.amazonaws.com/foundation-models",
        access.region
    );
    let signed = match access.headers(
        "GET",
        &endpoint,
        [("Accept".to_owned(), "application/json".to_owned())].into(),
        &[],
    ) {
        Ok(signed) => signed,
        Err(error) => return (false, error.to_string()),
    };
    let mut request = client
        .get(&endpoint)
        .timeout(std::time::Duration::from_secs(8))
        .header("Content-Type", "application/json");
    for (name, value) in signed {
        request = request.header(name, value);
    }
    let response = match super::validate_probe::send_probe(client, request).await {
        Ok(response) => response,
        Err(error) => return (false, format!("bedrock credential probe failed: {error}")),
    };
    if response.status().as_u16() == 200 {
        return (true, String::new());
    }
    let status = response.status().as_u16();
    let error_type = response
        .headers()
        .get("x-amzn-errortype")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(':').next())
        .unwrap_or_default()
        .to_owned();
    if error_type == "AccessDeniedException" {
        return (true, String::new());
    }
    let body = response.bytes().await.unwrap_or_default();
    let message = serde_json::from_slice::<Value>(&body[..body.len().min(64 * 1024)])
        .ok()
        .and_then(|value| {
            value
                .get("message")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_default();
    let mut reason = if error_type.is_empty() {
        format!("HTTP {status}")
    } else {
        error_type
    };
    if !message.is_empty() {
        reason = format!("{reason}: {message}");
    }
    (false, format!("AWS rejected the credentials ({reason})"))
}

// ---- compatible provider nodes (Go validate_node.go) ----

const VERSION_SEGMENT: &str = r"^v\d+(beta)?$";

/// Completes a configured endpoint into the chat-completions route (Go `chat.ChatCompletionsURL`).
pub(super) fn chat_completions_url(base_url: &str) -> String {
    let url = base_url.trim().trim_end_matches('/');
    if url.is_empty() {
        return base_url.to_owned();
    }
    const ROUTES: [&str; 8] = [
        "/chat/completions",
        "/messages",
        "/responses",
        "/completions",
        "/chat",
        "/embeddings",
        "/api/chat",
        "/api/generate",
    ];
    if ROUTES.iter().any(|route| url.ends_with(route)) {
        return url.to_owned();
    }
    let Some((_, rest)) = url.split_once("://") else {
        return format!("{url}/v1/chat/completions");
    };
    let path = rest.split_once('/').map_or("", |(_, path)| path);
    let trimmed = path.trim_matches('/');
    let last = trimmed.rsplit('/').next().unwrap_or_default();
    static VERSION: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(VERSION_SEGMENT).expect("version regex"));
    if trimmed.is_empty() {
        format!("{url}/v1/chat/completions")
    } else if VERSION.is_match(last) {
        format!("{url}/chat/completions")
    } else {
        url.to_owned()
    }
}

/// Models route beside the chat endpoint of a compatible node (Go `chat.CompatibleNodeModelsURL`).
pub(super) fn compatible_node_models_url(base_url: &str) -> String {
    let completed = chat_completions_url(base_url);
    match completed.strip_suffix("/chat/completions") {
        Some(route) => format!("{route}/models"),
        None => format!("{}/models", completed.trim_end_matches('/')),
    }
}

/// Maps a transport error text onto the node-validation wording (Go `validateNodeNetworkMessage`).
pub(super) fn node_network_message(error: &str) -> &'static str {
    let lower = error.to_lowercase();
    if lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("deadline exceeded")
    {
        "Request timeout - provider node not responding"
    } else if lower.contains("dns")
        || lower.contains("failed to lookup")
        || lower.contains("no such host")
    {
        "DNS lookup failed - invalid domain or network issue"
    } else if lower.contains("connection refused") || lower.contains("connection reset") {
        "Connection refused - provider node offline or unreachable"
    } else if lower.contains("certificate") {
        "SSL certificate verification failed"
    } else {
        "Network connection failed - check URL and network connectivity"
    }
}

fn first_listed_model(body: &[u8]) -> Option<String> {
    serde_json::from_slice::<Value>(body)
        .ok()?
        .pointer("/data/0/id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
}

/// Validates a key against a registered provider node; the result is the JSON body to answer with.
pub(super) async fn validate_node_connection(
    client: &reqwest::Client,
    node_id: &str,
    node_type: &str,
    base_url: &str,
    api_key: &str,
    psd: &Map<String, Value>,
) -> Value {
    let base_url = base_url.trim();
    if base_url.is_empty() {
        return json!({"valid":false,"supported":true,"error":"Missing base URL for provider node"});
    }
    let verdict =
        |valid: bool, error: Option<&str>| json!({"valid":valid,"supported":true,"error":error});
    let bearer = format!("Bearer {api_key}");

    if node_id.starts_with("custom-embedding-") || node_type == "custom-embedding" {
        let base = base_url.trim_end_matches('/');
        let probe = probe_do(
            client,
            "GET",
            &format!("{base}/models"),
            headers([("Authorization", &bearer)]),
            None,
        )
        .await;
        match probe {
            Ok((200, _)) => return verdict(true, None),
            Ok((status, _)) if is_auth_status(status) => {
                return verdict(false, Some("Invalid API key"));
            }
            _ => {}
        }
        let payload = json_bytes(&json!({"model":"test","input":"ping"}));
        return match probe_do(
            client,
            "POST",
            &format!("{base}/embeddings"),
            headers([
                ("Authorization", &bearer),
                ("Content-Type", "application/json"),
            ]),
            payload,
        )
        .await
        {
            Err(error) => verdict(false, Some(node_network_message(&error))),
            Ok((status, _)) if is_auth_status(status) => verdict(false, Some("Invalid API key")),
            Ok(_) => verdict(true, None),
        };
    }

    if node_id.starts_with("anthropic-compatible-") || node_type == "anthropic-compatible" {
        // The address a chat request goes to; the model list stands beside it.
        let messages_url = busbar_chat::lanes::compat::compatible_node_lane_url(
            "anthropic-compatible-node",
            "",
            base_url,
        );
        let root = messages_url.strip_suffix("/messages").unwrap_or(&messages_url);
        let assigned = psd_str(psd, &["assignedModel"]);
        let anthropic_headers = |content_type: bool| {
            let mut out = headers([
                ("x-api-key", api_key),
                ("anthropic-version", "2023-06-01"),
                ("Authorization", &bearer),
            ]);
            if content_type {
                out.insert("Content-Type".into(), "application/json".into());
            }
            out
        };
        if assigned.is_empty() {
            let (status, body) = match probe_do(
                client,
                "GET",
                &format!("{root}/models"),
                anthropic_headers(false),
                None,
            )
            .await
            {
                Err(error) => return verdict(false, Some(node_network_message(&error))),
                Ok(result) => result,
            };
            if is_auth_status(status) {
                return verdict(false, Some("Invalid API key"));
            }
            if !(200..300).contains(&status) {
                return verdict(false, Some(&format!("Unexpected status ({status})")));
            }
            let Some(model) = first_listed_model(&body) else {
                return json!({"valid":false,"supported":false,"error":"No model available for validation"});
            };
            let payload = chat_probe_payload(&model, true);
            return match probe_do(
                client,
                "POST",
                &messages_url,
                anthropic_headers(true),
                payload,
            )
            .await
            {
                Err(error) => verdict(false, Some(node_network_message(&error))),
                Ok((status, _)) if is_auth_status(status) => {
                    verdict(false, Some("Invalid API key"))
                }
                Ok((200..=299, _)) => verdict(true, None),
                Ok((status, _)) => verdict(false, Some(&format!("Unexpected status ({status})"))),
            };
        }
        let payload = chat_probe_payload(&assigned, true);
        let first = probe_do(
            client,
            "POST",
            &messages_url,
            anthropic_headers(true),
            payload,
        )
        .await;
        return match first {
            Ok((status, _)) => {
                if is_auth_status(status) {
                    verdict(false, Some("Invalid API key"))
                } else {
                    verdict(true, None)
                }
            }
            Err(error) => verdict(false, Some(node_network_message(&error))),
        };
    }

    let base = base_url.trim_end_matches('/');
    let (status, body) = match probe_do(
        client,
        "GET",
        &compatible_node_models_url(base),
        headers([("Authorization", &bearer)]),
        None,
    )
    .await
    {
        Err(error) => return verdict(false, Some(node_network_message(&error))),
        Ok(result) => result,
    };
    if is_auth_status(status) {
        return verdict(false, Some("Invalid API key"));
    }
    let assigned = psd_str(psd, &["assignedModel"]);
    let no_list = status == 404;
    if no_list && assigned.is_empty() {
        return verdict(false, Some("/models endpoint not found - try chat validation with model ID"));
    }
    if !no_list && !(200..300).contains(&status) {
        return verdict(false, Some(&format!("Unexpected status ({status})")));
    }
    // Public proxies answer GET /models without auth: prove the key on /chat/completions.
    let model = if assigned.is_empty() {
        first_listed_model(&body)
    } else {
        Some(assigned)
    };
    let Some(model) = model else {
        return json!({"valid":false,"supported":false,"error":"No model available for validation"});
    };
    let chat = probe_do(
        client,
        "POST",
        &chat_completions_url(base),
        headers([
            ("Authorization", &bearer),
            ("Content-Type", "application/json"),
        ]),
        chat_probe_payload(&model, true),
    )
    .await;
    match chat {
        Ok((chat_status, _)) if is_auth_status(chat_status) => verdict(false, Some("Invalid API key")),
        // Without a list, the chat answer is the only proof.
        Ok((200..=299, _)) if no_list => verdict(true, None),
        // Newer GPT models refuse the cap of this probe, which they only say to a good key.
        Ok((400, answer)) if no_list && String::from_utf8_lossy(&answer).contains("max_tokens") => {
            verdict(true, None)
        }
        Ok((chat_status, _)) if no_list => {
            verdict(false, Some(&format!("Unexpected status ({chat_status})")))
        }
        Err(error) if no_list => verdict(false, Some(node_network_message(&error))),
        _ if status == 200 => verdict(true, None),
        _ => verdict(false, Some(&format!("Unexpected status ({status})"))),
    }
}
