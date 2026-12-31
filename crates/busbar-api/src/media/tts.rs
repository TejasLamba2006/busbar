//! Text-to-speech lanes that are not the OpenAI speech contract: Edge TTS and
//! Google Translate synthesizers, NVIDIA NIM and Xiaomi MiMo. `dispatch`
//! claims a speech request only for those providers.

use std::{
    sync::LazyLock,
    time::{Duration, Instant},
};

use axum::{
    body::Body,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::Engine;
use busbar_db::repo::ProviderConnection;
use regex::Regex;
use serde_json::{Value, json};

use super::{
    error_json::json_error,
    stt::{credential, finish_success, lock_on_failure, pinned_id, rotation},
};
use crate::ApiState;

const USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/146.0.0.0 Safari/537.36";
const BING_TRANSLATOR: &str = "https://www.bing.com/translator";
const BING_SPEECH: &str =
    "https://www.bing.com/tfettts?isVertical=1&&IG=1&IID=translator.5023&SFX=1";
const GOOGLE_TRANSLATE: &str = "https://translate.google.com/";
const GOOGLE_BATCH: &str = "https://translate.google.com/_/TranslateWebserverUi/data/batchexecute";
const BING_TOKEN_TTL: Duration = Duration::from_secs(5 * 60);
const GOOGLE_TOKEN_TTL: Duration = Duration::from_secs(11 * 60);
const NVIDIA_DEFAULT_URL: &str = "https://integrate.api.nvidia.com/v1/audio/speech";
const MIMO_DEFAULT_MODEL: &str = "mimo-v2.5-tts";
const MIMO_DEFAULT_VOICE: &str = "mimo_default";

static BING_HELPER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"params_AbusePreventionHelper\s*=\s*\[([^,]+),([^,]+),").expect("regex")
});
static GOOGLE_FSID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#""FdrFJe":"(.*?)""#).expect("regex"));
static GOOGLE_BL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#""cfb2h":"(.*?)""#).expect("regex"));
static GOOGLE_SANITIZE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"[@^*()\\/\-_+=><"'`\x{201c}\x{201d}\x{3010}\x{3011}]"#).expect("regex")
});

#[derive(Clone, Default)]
struct BingToken {
    key: String,
    token: String,
    cookie: String,
    fetched: Option<Instant>,
}

#[derive(Clone, Default)]
struct GoogleToken {
    fsid: String,
    bl: String,
    fetched: Option<Instant>,
}

static BING: LazyLock<tokio::sync::Mutex<BingToken>> = LazyLock::new(Default::default);
static GOOGLE: LazyLock<tokio::sync::Mutex<GoogleToken>> = LazyLock::new(Default::default);

/// Direct client for the public synthesizer sites: no proxy, redirects are
/// refused to internal targets.
fn direct_client() -> reqwest::Client {
    super::guard::client(super::guard::Reach::Public)
}

/// The clients a synthesizer dials with: the media client (optional) and the
/// direct fallback.
#[derive(Clone, Copy)]
pub(super) struct Net<'a> {
    pub primary: Option<&'a reqwest::Client>,
    pub direct: &'a reqwest::Client,
}

const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

impl Net<'_> {
    /// Runs the request on the primary client; a transport-level failure is
    /// retried once on the direct client (a real upstream status never is).
    pub(super) async fn send(
        &self,
        build: impl Fn(&reqwest::Client) -> reqwest::RequestBuilder,
    ) -> Result<reqwest::Response, reqwest::Error> {
        let Some(primary) = self.primary else {
            return build(self.direct).timeout(REQUEST_TIMEOUT).send().await;
        };
        match build(primary).timeout(REQUEST_TIMEOUT).send().await {
            Err(_) => build(self.direct).timeout(REQUEST_TIMEOUT).send().await,
            ok => ok,
        }
    }
}

// ----------------------------------------------------------------- Edge TTS

async fn bing_token(
    net: Net<'_>,
    translator_url: &str,
) -> Result<(String, String, String), String> {
    let mut cache = BING.lock().await;
    if let Some(fetched) = cache.fetched
        && !cache.key.is_empty()
        && !cache.token.is_empty()
        && fetched.elapsed() < BING_TOKEN_TTL
    {
        return Ok((cache.key.clone(), cache.token.clone(), cache.cookie.clone()));
    }
    let response = net
        .send(|client| {
            client
                .get(translator_url)
                .header("User-Agent", USER_AGENT)
                .header("Accept-Language", "en-US,en;q=0.9")
        })
        .await
        .map_err(|error| format!("fetch bing translator: {error}"))?;
    let cookies = response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .map(|cookie| cookie.split(';').next().unwrap_or(cookie).to_owned())
        .collect::<Vec<_>>()
        .join("; ");
    let page = response
        .bytes()
        .await
        .map_err(|error| format!("read bing response: {error}"))?;
    let page = String::from_utf8_lossy(&page[..page.len().min(4 << 20)]).into_owned();
    let captures = BING_HELPER
        .captures(&page)
        .ok_or("failed to parse Bing token from translator page")?;
    cache.key = captures[1].to_owned();
    cache.token = captures[2].trim_matches('"').to_owned();
    cache.cookie = cookies;
    cache.fetched = Some(Instant::now());
    Ok((cache.key.clone(), cache.token.clone(), cache.cookie.clone()))
}

fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&#34;")
        .replace('\'', "&#39;")
}

pub(super) fn build_edge_ssml(lang: &str, gender: &str, voice: &str, text: &str) -> String {
    format!(
        "<speak version='1.0' xml:lang='{lang}'><voice xml:lang='{lang}' xml:gender='{gender}' name='{voice}'><prosody rate='0.00%'>{text}</prosody></voice></speak>",
        lang = xml_escape(lang),
        gender = xml_escape(gender),
        voice = xml_escape(voice),
        text = xml_escape(text),
    )
}

/// Endpoints the synthesizers dial; tests aim them at a local stand-in.
pub(super) struct Sites {
    pub bing_translator: String,
    pub bing_speech: String,
    pub google_translate: String,
    pub google_batch: String,
}

impl Sites {
    pub(super) fn production() -> Self {
        Self {
            bing_translator: BING_TRANSLATOR.into(),
            bing_speech: BING_SPEECH.into(),
            google_translate: GOOGLE_TRANSLATE.into(),
            google_batch: GOOGLE_BATCH.into(),
        }
    }
}

/// Microsoft Edge / Bing translator speech.
pub(super) async fn synthesize_edge(
    net: Net<'_>,
    sites: &Sites,
    text: &str,
    voice: &str,
) -> Result<Vec<u8>, String> {
    if text.trim().is_empty() {
        return Err("empty text for TTS".into());
    }
    let voice = if matches!(voice, "" | "default" | "alloy") {
        "en-US-AriaNeural"
    } else {
        voice
    };
    let parts: Vec<&str> = voice.split('-').collect();
    let lang = if parts.len() >= 2 {
        format!("{}-{}", parts[0], parts[1])
    } else {
        "en-US".to_owned()
    };
    let lowered = voice.to_ascii_lowercase();
    let gender = if lowered.contains("male") && !lowered.contains("female") {
        "Male"
    } else {
        "Female"
    };
    let (key, token, cookie) = bing_token(net, &sites.bing_translator).await?;
    let ssml = build_edge_ssml(&lang, gender, voice, text);
    let form = [("ssml", ssml), ("token", token), ("key", key)];
    let response = net
        .send(|client| {
            let mut request = client
                .post(&sites.bing_speech)
                .header("Accept", "*/*")
                .header("Origin", "https://www.bing.com")
                .header("Referer", "https://www.bing.com/translator")
                .header("User-Agent", USER_AGENT)
                .form(&form);
            if !cookie.is_empty() {
                request = request.header("Cookie", &cookie);
            }
            request
        })
        .await
        .map_err(|error| format!("bing speech request failed: {error}"))?;
    let status = response.status();
    let bytes = response
        .bytes()
        .await
        .map_err(|error| format!("read speech response: {error}"))?;
    if status != StatusCode::OK {
        return Err(format!(
            "bing speech returned {}: {}",
            status.as_u16(),
            String::from_utf8_lossy(&bytes[..bytes.len().min(1 << 20)])
        ));
    }
    // Payloads under 1KiB are error pages, not audio.
    if bytes.len() < 1024 {
        return Err("bing TTS returned empty audio".into());
    }
    Ok(bytes[..bytes.len().min(16 << 20)].to_vec())
}

// --------------------------------------------------------------- Google TTS

async fn google_token(net: Net<'_>, translate_url: &str) -> Result<(String, String), String> {
    let mut cache = GOOGLE.lock().await;
    if let Some(fetched) = cache.fetched
        && !cache.fsid.is_empty()
        && !cache.bl.is_empty()
        && fetched.elapsed() < GOOGLE_TOKEN_TTL
    {
        return Ok((cache.fsid.clone(), cache.bl.clone()));
    }
    let response = net
        .send(|client| client.get(translate_url).header("User-Agent", USER_AGENT))
        .await
        .map_err(|error| format!("fetch google translate: {error}"))?;
    let page = response
        .bytes()
        .await
        .map_err(|error| format!("read google translate page: {error}"))?;
    let page = String::from_utf8_lossy(&page[..page.len().min(4 << 20)]).into_owned();
    let (Some(fsid), Some(bl)) = (GOOGLE_FSID.captures(&page), GOOGLE_BL.captures(&page)) else {
        return Err("failed to parse Google TTS tokens".into());
    };
    cache.fsid = fsid[1].to_owned();
    cache.bl = bl[1].to_owned();
    cache.fetched = Some(Instant::now());
    Ok((cache.fsid.clone(), cache.bl.clone()))
}

/// Google Translate speech.
pub(super) async fn synthesize_google(
    net: Net<'_>,
    sites: &Sites,
    text: &str,
    voice: &str,
) -> Result<Vec<u8>, String> {
    if text.trim().is_empty() {
        return Err("empty text for TTS".into());
    }
    let lang = if matches!(voice, "" | "default" | "alloy") {
        "en"
    } else {
        voice
    };
    let clean = GOOGLE_SANITIZE.replace_all(text, " ").replace(", ", ". ");
    let (fsid, bl) = google_token(net, &sites.google_translate).await?;
    let request_id = (100_000 + rand::random_range(0..90_000)).to_string();
    let inner = json!([clean, lang, null, "undefined", [0]]).to_string();
    let batch = json!([[["jQ1olc", inner, null, "generic"]]]).to_string();
    let query = [
        ("rpcids", "jQ1olc"),
        ("f.sid", fsid.as_str()),
        ("bl", bl.as_str()),
        ("hl", lang),
        ("soc-app", "1"),
        ("soc-platform", "1"),
        ("soc-device", "1"),
        ("_reqid", request_id.as_str()),
        ("rt", "c"),
    ];
    let form = [("f.req", batch)];
    let response = net
        .send(|client| {
            client
                .post(&sites.google_batch)
                .query(&query)
                .header("Referer", "https://translate.google.com/")
                .header("User-Agent", USER_AGENT)
                .form(&form)
        })
        .await
        .map_err(|error| format!("google TTS request failed: {error}"))?;
    let body = response
        .bytes()
        .await
        .map_err(|error| format!("read google TTS response: {error}"))?;
    let body = String::from_utf8_lossy(&body[..body.len().min(16 << 20)]).into_owned();
    decode_google_batch(&body)
}

/// Pulls the base64 audio out of a `batchexecute` answer: the `)]}'` preamble,
/// length-prefixed chunks, and the audio inside the first item's JSON string.
fn decode_google_batch(body: &str) -> Result<Vec<u8>, String> {
    let batch = body
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line.trim()).ok())
        .find(|value| value.is_array())
        .ok_or("no batch response from Google TTS")?;
    let batch = batch
        .as_array()
        .filter(|items| !items.is_empty())
        .ok_or("empty batch response from Google TTS")?;
    let item = batch[0]
        .as_array()
        .filter(|item| item.len() >= 3)
        .ok_or("malformed batch item from Google TTS")?;
    let inner = item[2].as_str().ok_or("no audio string in batch item")?;
    let audio: Vec<Value> =
        serde_json::from_str(inner).map_err(|error| format!("unmarshal audio array: {error}"))?;
    let encoded = audio
        .first()
        .and_then(Value::as_str)
        .filter(|encoded| encoded.len() >= 100)
        .ok_or("Google TTS returned invalid or empty audio")?;
    base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|error| format!("decode audio base64: {error}"))
}

// ------------------------------------------------------------------ shared

/// The raw audio (or `{audio, format}` JSON for `response_format=json`).
pub(super) fn tts_response(
    query: Option<&str>,
    requested_format: &str,
    audio: Vec<u8>,
    mime: &str,
    ext: &str,
) -> Response {
    let query_json = query.is_some_and(|query| {
        url::form_urlencoded::parse(query.as_bytes())
            .any(|(key, value)| key == "response_format" && value == "json")
    });
    if requested_format == "json" || query_json {
        return (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/json")],
            json!({"format": ext, "audio": base64::engine::general_purpose::STANDARD.encode(&audio)})
                .to_string(),
        )
            .into_response();
    }
    let length = audio.len().to_string();
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, mime.to_owned()),
            (header::CONTENT_LENGTH, length),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"speech.{ext}\""),
            ),
        ],
        Body::from(audio),
    )
        .into_response()
}

/// One failed account attempt; `retryable` lets the rotation try the next one.
pub(super) struct Attempt {
    status: StatusCode,
    message: String,
    retryable: bool,
}

pub(super) fn attempt_error(status: u16, message: impl Into<String>, retryable: bool) -> Attempt {
    Attempt {
        status: StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
        message: message.into(),
        retryable,
    }
}

/// Rotates the provider's accounts: failures lock the account/model, a
/// non-retryable failure (or a pinned connection) ends the request with that
/// failure, and running out of accounts answers the last failure or 404.
pub(super) async fn rotate<F, Fut>(
    state: &ApiState,
    provider: &str,
    lock_model: &str,
    pinned: Option<&str>,
    attempt: F,
) -> Response
where
    F: Fn(ProviderConnection, Value) -> Fut,
    Fut: Future<Output = Result<Response, Attempt>>,
{
    let connections = match rotation(state, provider, "tts", pinned, lock_model) {
        Ok(connections) => connections,
        Err(error) => return error.into_response(),
    };
    let mut last: Option<Attempt> = None;
    for connection in connections {
        let data: Value = serde_json::from_str(&connection.data).unwrap_or(Value::Null);
        match attempt(connection, data).await {
            Ok(response) => return response,
            Err(failure) => {
                let stop = !failure.retryable || pinned.is_some();
                last = Some(failure);
                if stop {
                    break;
                }
            }
        }
    }
    match last {
        Some(failure) => json_error(failure.status, failure.message),
        None => json_error(
            StatusCode::NOT_FOUND,
            format!(
                "no active connections for provider: {}",
                busbar_chat::resolution::public_provider_name(&state.repo, provider)
            ),
        ),
    }
}

// -------------------------------------------------------------------- NVIDIA

fn nvidia_url(data: &Value) -> String {
    if let Some(base) = data
        .get("baseUrl")
        .and_then(Value::as_str)
        .filter(|base| !base.is_empty())
    {
        return base.trim_end_matches('/').to_owned();
    }
    busbar_providers::registry::get("nvidia")
        .and_then(|config| config.base_url)
        .filter(|base| !base.is_empty())
        .map_or_else(
            || NVIDIA_DEFAULT_URL.to_owned(),
            |base| base.trim_end_matches('/').to_owned(),
        )
}

/// One NVIDIA NIM attempt against an explicit endpoint.
#[allow(clippy::too_many_arguments)] // Values belong to one NVIDIA request attempt, not reusable state.
async fn nvidia_attempt(
    state: &ApiState,
    connection: &ProviderConnection,
    data: &Value,
    model: &str,
    input: &str,
    voice: &str,
    query: Option<&str>,
    response_format: &str,
) -> Result<Response, Attempt> {
    let key = credential(data);
    if key.is_empty() {
        return Err(attempt_error(401, "no API key found for nvidia", true));
    }
    let model_id = model
        .split('/')
        .next()
        .filter(|id| !id.is_empty())
        .unwrap_or("fastpitch");
    let voice_id = if matches!(voice, "" | "alloy") {
        model.split('/').nth(1).unwrap_or("default")
    } else {
        voice
    };
    let payload = json!({"input": {"text": input}, "voice": voice_id, "model": model_id});
    let target = nvidia_url(data);
    crate::media::meter::note_connection(connection);
    let client = super::forward_conn::connection_client(state, &connection.provider, data, false, &target)
        .map_err(|message| attempt_error(502, message, true))?;
    let response = client
        .post(target)
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {key}"))
        .body(payload.to_string())
        .send()
        .await
        .map_err(|error| attempt_error(502, format!("nvidia tts request failed: {error}"), true))?;
    let status = response.status();
    if status != StatusCode::OK {
        let raw = response.bytes().await.unwrap_or_default();
        let head = &raw[..raw.len().min(1 << 20)];
        let text = String::from_utf8_lossy(head).trim().to_owned();
        let text = if text.is_empty() {
            status.to_string()
        } else {
            text
        };
        let retryable = lock_on_failure(state, connection, model, status.as_u16(), &text, head);
        return Err(attempt_error(status.as_u16(), text, retryable));
    }
    let audio = response
        .bytes()
        .await
        .map_err(|_| attempt_error(502, "failed to read nvidia audio response", true))?;
    finish_success(state, connection, model);
    Ok(tts_response(
        query,
        response_format,
        audio.to_vec(),
        "audio/wav",
        "wav",
    ))
}

/// NVIDIA NIM speech with account rotation.
pub(super) async fn nvidia_speech(
    state: &ApiState,
    model: &str,
    pinned: Option<&str>,
    input: &str,
    voice: &str,
    query: Option<&str>,
    response_format: &str,
) -> Response {
    rotate(
        state,
        "nvidia",
        model,
        pinned,
        |connection, data| async move {
            nvidia_attempt(
                state,
                &connection,
                &data,
                model,
                input,
                voice,
                query,
                response_format,
            )
            .await
        },
    )
    .await
}

// ---------------------------------------------------------------------- MiMo

/// Splits `modelId/voiceId` against the single known MiMo model.
pub(super) fn parse_mimo_model_voice(model: &str) -> (String, String) {
    if model.is_empty() || model == MIMO_DEFAULT_MODEL {
        return (MIMO_DEFAULT_MODEL.into(), MIMO_DEFAULT_VOICE.into());
    }
    if let Some(voice) = model.strip_prefix(&format!("{MIMO_DEFAULT_MODEL}/")) {
        return (MIMO_DEFAULT_MODEL.into(), voice.to_owned());
    }
    match model.rsplit_once('/') {
        Some((before, after)) if !before.is_empty() => (before.to_owned(), after.to_owned()),
        _ => (MIMO_DEFAULT_MODEL.into(), MIMO_DEFAULT_VOICE.into()),
    }
}

/// Chat-completions payload: target text as `assistant`, style/language
/// instructions as `user`, voice via the top-level `audio.voice`.
pub(super) fn mimo_payload(request: &Value, model: &str) -> Value {
    let (model_id, voice_id) = parse_mimo_model_voice(model);
    let mut instructions = Vec::new();
    if let Some(language) = request
        .get("language")
        .and_then(Value::as_str)
        .filter(|l| !l.is_empty())
    {
        instructions.push(format!("Speak in {language}."));
    }
    if let Some(style) = request
        .get("style")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        instructions.push(style.to_owned());
    }
    let input = request
        .get("input")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let mut messages = vec![json!({"role": "assistant", "content": input})];
    if !instructions.is_empty() {
        messages.insert(
            0,
            json!({"role": "user", "content": instructions.join(" ")}),
        );
    }
    json!({
        "model": model_id,
        "stream": false,
        "messages": messages,
        "audio": {"format": "wav", "voice": voice_id},
    })
}

async fn mimo_attempt(
    state: &ApiState,
    connection: &ProviderConnection,
    data: &Value,
    model: &str,
    payload: &Value,
    response_format: &str,
) -> Result<Response, Attempt> {
    let key = credential(data);
    if key.is_empty() {
        return Err(attempt_error(401, "no API key found", true));
    }
    let url = data
        .get("baseUrl")
        .and_then(Value::as_str)
        .filter(|base| !base.is_empty())
        .or_else(|| busbar_providers::registry::get("xiaomi-mimo").and_then(|config| config.base_url))
        .unwrap_or_default();
    crate::media::meter::note_connection(connection);
    let client = super::forward_conn::connection_client(state, &connection.provider, data, false, url)
        .map_err(|message| attempt_error(502, message, true))?;
    let response = client
        .post(url)
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {key}"))
        .body(payload.to_string())
        .send()
        .await
        .map_err(|error| attempt_error(502, format!("upstream error: {error}"), true))?;
    let status = response.status();
    let raw = response
        .bytes()
        .await
        .map_err(|error| attempt_error(502, error.to_string(), true))?;
    let raw = &raw[..raw.len().min(16 << 20)];
    // The upstream body may be non-JSON; a parse failure is tolerated.
    let parsed: Value = serde_json::from_slice(raw).unwrap_or(Value::Null);
    let upstream_message = parsed
        .pointer("/error/message")
        .and_then(Value::as_str)
        .filter(|message| !message.is_empty());
    if status != StatusCode::OK {
        let text = String::from_utf8_lossy(raw).trim().to_owned();
        let message = match (upstream_message, text.is_empty()) {
            (Some(message), _) => message.to_owned(),
            (None, false) => text,
            (None, true) => format!("MiMo TTS error ({})", status.as_u16()),
        };
        let snippet = String::from_utf8_lossy(&raw[..raw.len().min(500)]);
        let retryable = lock_on_failure(state, connection, model, status.as_u16(), &snippet, raw);
        return Err(attempt_error(502, message, retryable));
    }
    let audio = parsed
        .pointer("/choices/0/message/audio/data")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let format = parsed
        .pointer("/choices/0/message/audio/format")
        .and_then(Value::as_str)
        .filter(|format| !format.is_empty())
        .unwrap_or("wav");
    if audio.is_empty() {
        return Err(attempt_error(
            502,
            upstream_message.unwrap_or("MiMo TTS returned no audio"),
            false,
        ));
    }
    if response_format == "json" {
        finish_success(state, connection, model);
        return Ok((
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/json")],
            json!({"audio": audio, "format": format}).to_string(),
        )
            .into_response());
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(audio)
        .map_err(|_| attempt_error(502, "MiMo TTS returned invalid audio", false))?;
    finish_success(state, connection, model);
    let length = decoded.len().to_string();
    Ok((
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, format!("audio/{format}")),
            (header::CONTENT_LENGTH, length),
        ],
        Body::from(decoded),
    )
        .into_response())
}

// ------------------------------------------------------------------ dispatch

/// Claims a speech request for the providers in this module.
pub(super) async fn dispatch(
    state: &ApiState,
    body: &[u8],
    headers: &HeaderMap,
    query: Option<&str>,
) -> Option<Response> {
    let request: Value = serde_json::from_slice(body).ok()?;
    let requested = request.get("model").and_then(Value::as_str)?;
    let target = busbar_chat::resolution::resolve_model(&state.chat, requested).ok()?;
    let provider = busbar_providers::models::resolve_provider_alias(&target.provider);
    let input = request
        .get("input")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let voice = request
        .get("voice")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let format = request
        .get("response_format")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let pinned = pinned_id(headers, &target.connection_id);
    let direct = direct_client();
    let net = Net {
        primary: Some(&state.http),
        direct: &direct,
    };
    match provider {
        "edge-tts" => {
            let voice = if matches!(voice, "" | "alloy" | "default") {
                target.model.split('/').next().unwrap_or_default()
            } else {
                voice
            };
            let voice = if matches!(voice, "" | "edge-tts") {
                "en-US-AriaNeural"
            } else {
                voice
            };
            Some(
                match synthesize_edge(net, &Sites::production(), input, voice).await {
                    Ok(audio) => tts_response(query, format, audio, "audio/mpeg", "mp3"),
                    Err(message) => json_error(StatusCode::BAD_GATEWAY, message),
                },
            )
        }
        "google-tts" => {
            let lang = if matches!(voice, "" | "alloy" | "default") {
                target.model.split('/').next().unwrap_or_default()
            } else {
                voice
            };
            let lang = if matches!(lang, "" | "google-tts") {
                "en"
            } else {
                lang
            };
            Some(
                match synthesize_google(net, &Sites::production(), input, lang).await {
                    Ok(audio) => tts_response(query, format, audio, "audio/mpeg", "mp3"),
                    Err(message) => json_error(StatusCode::BAD_GATEWAY, message),
                },
            )
        }
        "nvidia" => {
            Some(nvidia_speech(state, &target.model, pinned, input, voice, query, format).await)
        }
        "soniox" | "smallest" | "sarvam" => {
            Some(super::speech_vendors::speech(state, provider, &target.model, pinned, query, &request).await)
        }
        "xiaomi-mimo" => {
            let payload = mimo_payload(&request, &target.model);
            Some(
                rotate(
                    state,
                    "xiaomi-mimo",
                    &target.model,
                    pinned,
                    |connection, data| {
                        let payload = &payload;
                        let model = &target.model;
                        async move {
                            mimo_attempt(state, &connection, &data, model, payload, format).await
                        }
                    },
                )
                .await,
            )
        }
        _ => None,
    }
}

#[cfg(test)]
#[path = "tts_test.rs"]
mod tts_test;
