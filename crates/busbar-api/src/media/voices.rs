use std::{
    collections::BTreeMap,
    process::Command,
    sync::{LazyLock, Mutex},
};

use axum::{
    Json, Router,
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::ApiState;

const EDGE_VOICES_URL: &str = "https://speech.platform.bing.com/consumer/speech/synthesize/readaloud/voices/list?trustedclienttoken=6A5AA1D4EAFF4E9FB37E23D68491D6F4";

#[cfg(test)]
thread_local! {
    static ELEVENLABS_VOICES_URL_OVERRIDE: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// A data-residency key is refused by the global server, so the account's own address counts.
fn elevenlabs_voices_url(data: &Value) -> String {
    #[cfg(test)]
    if let Some(url) = ELEVENLABS_VOICES_URL_OVERRIDE.with(|url| url.borrow().clone()) {
        return url;
    }
    format!("{}/v1/voices", super::super::speech_vendors::root("elevenlabs", data))
}
const MAX_VOICE_RESPONSE_BYTES: usize = 8 << 20;
const VOICE_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);
type VoiceCache = BTreeMap<String, (std::time::Instant, Vec<Value>)>;
static VOICE_CACHE: LazyLock<Mutex<VoiceCache>> = LazyLock::new(Default::default);

fn cached_voices(key: &str) -> Option<Vec<Value>> {
    VOICE_CACHE
        .lock()
        .ok()?
        .get(key)
        .filter(|(created, _)| created.elapsed() < VOICE_CACHE_TTL)
        .map(|(_, voices)| voices.clone())
}

fn cache_voices(key: String, voices: &[Value]) {
    if let Ok(mut cache) = VOICE_CACHE.lock() {
        cache.insert(key, (std::time::Instant::now(), voices.to_vec()));
    }
}

fn cached_static_voices(key: &str, load: fn() -> Vec<Value>) -> Result<Vec<Value>, String> {
    if let Some(cached) = cached_voices(key) {
        return Ok(cached);
    }
    let voices = load();
    cache_voices(key.to_owned(), &voices);
    Ok(voices)
}

fn edge_voices_url() -> String {
    #[cfg(test)]
    if let Some(url) = tests::forced_edge_url() {
        return url;
    }
    EDGE_VOICES_URL.to_owned()
}

pub(super) fn dashboard_routes() -> Router<ApiState> {
    Router::new()
        .route("/api/media-providers/tts/voices", get(list_voices))
        .route("/api/media-providers/tts/inworld/voices", get(list_voices))
        .route("/api/media-providers/tts/minimax/voices", get(list_voices))
        .route("/api/media-providers/tts/deepgram/voices", get(list_voices))
        .route(
            "/api/media-providers/tts/elevenlabs/voices",
            get(list_voices),
        )
}

#[derive(Deserialize)]
pub(super) struct VoiceQuery {
    provider: Option<String>,
    lang: Option<String>,
    voice_type: Option<String>,
    #[serde(rename = "apiKey")]
    api_key: Option<String>,
}

pub(super) async fn api_voices(
    state: State<ApiState>,
    Query(query): Query<VoiceQuery>,
    request: axum::extract::Request,
) -> Response {
    let provider = query.provider.as_deref().filter(|provider| !provider.is_empty());
    let Some(provider) = provider else {
        return error(StatusCode::BAD_REQUEST, "missing provider query parameter");
    };
    let Some(config) = busbar_providers::registry::get(provider) else {
        return error(StatusCode::NOT_FOUND, format!("unknown provider: {provider}"));
    };
    if config.voices_url.is_none() && config.tts_url.is_none() {
        return error(StatusCode::NOT_FOUND, format!("no voices endpoint for provider: {provider}"));
    }
    list_voices(state, Query(query), request).await
}

pub(super) async fn list_voices(
    State(state): State<ApiState>,
    Query(query): Query<VoiceQuery>,
    request: axum::extract::Request,
) -> Response {
    let key = request
        .extensions()
        .get::<busbar_auth::AuthenticatedApiKey>()
        .map(|key| key.0.clone());
    // The voices come from the caller's own account: a client's, never the operator's.
    let state = state.scoped(key.as_ref());
    // Go `MediaHandler.HandleAudioVoices`: the dashboard lists Edge voices when no provider is named.
    let provider = query.provider.as_deref().filter(|provider| !provider.is_empty()).unwrap_or("edge-tts");
    // A key with a model list lists the voices of the providers it lists, and only those.
    if let Some(key) = &key {
        let memo = state.chat.request_memo();
        match busbar_chat::key_access::Access::open(&state.chat, &memo, key) {
            Ok(None) => {}
            Ok(Some(access)) => // The provider is named outright, so it is judged as named, not by where a bare name resolves.
            match access.allows_listed(provider, false, true) {
                Ok(true) => {}
                Ok(false) => {
                    return error(StatusCode::FORBIDDEN, busbar_chat::lanes::access::denial_message(provider));
                }
                Err(failure) => return error(StatusCode::SERVICE_UNAVAILABLE, failure.to_string()),
            },
            Err(failure) => return error(StatusCode::SERVICE_UNAVAILABLE, failure.to_string()),
        }
    }
    let result = match provider {
        "edge-tts" => edge_voices(&state).await,
        "deepgram" => cloud_voices(&state, "deepgram").await,
        "inworld" => cloud_voices(&state, "inworld").await,
        "minimax" | "minimax-cn" => {
            minimax_voices(
                &state,
                provider,
                query.voice_type.as_deref().unwrap_or("all"),
            )
            .await
        }
        "elevenlabs" => elevenlabs_voices(&state, query.api_key.as_deref()).await,
        "soniox" | "smallest" => vendor_voices(&state, provider).await,
        "sarvam" => cached_static_voices("sarvam", super::super::speech_vendors::sarvam_voices),
        "gemini" => cached_static_voices("gemini", gemini_voices),
        "local-device" => Ok(local_voices()),
        _ => {
            return error(
                StatusCode::BAD_REQUEST,
                format!("Provider '{provider}' does not support voice listing"),
            );
        }
    };
    let mut voices = match result {
        Ok(voices) => voices,
        Err(message) => return error(StatusCode::BAD_GATEWAY, message),
    };
    if let Some(lang) = query.lang.as_deref().filter(|lang| !lang.is_empty()) {
        voices.retain(|voice| voice.get("lang").and_then(Value::as_str) == Some(lang));
    }
    Json(group_voices(voices)).into_response()
}

async fn edge_voices(state: &ApiState) -> Result<Vec<Value>, String> {
    if let Some(voices) = cached_voices("edge") {
        return Ok(voices);
    }
    let response = state.http.get(edge_voices_url())
        .header("user-agent", "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/146.0.0.0 Safari/537.36")
        .send().await.map_err(|error| error.to_string())?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("Edge TTS voices fetch failed: {}", status.as_u16()));
    }
    let bytes = response_bytes(response).await?;
    let raw: Vec<Value> = serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
    let voices = raw.iter().map(|voice| {
        let locale = voice.get("Locale").and_then(Value::as_str).unwrap_or_default();
        let (lang, country) = locale.split_once('-').unwrap_or((locale, ""));
        let name = voice.get("FriendlyName").and_then(Value::as_str)
            .filter(|name| !name.is_empty())
            .or_else(|| voice.get("ShortName").and_then(Value::as_str)).unwrap_or_default()
            .replace("Microsoft ", "").replace(" Online (Natural) - ", " (");
        json!({"id":voice.get("ShortName"),"name":name,"locale":locale,"lang":lang,"country":country,
            "countryName":country_name(country, lang),"langName":language_name(lang),"gender":voice.get("Gender")})
    }).collect::<Vec<_>>();
    cache_voices("edge".into(), &voices);
    Ok(voices)
}

async fn cloud_voices(state: &ApiState, provider: &str) -> Result<Vec<Value>, String> {
    let connections = state
        .repo
        .get_provider_connections_in_scope(provider, true, state.client_id())
        .map_err(|error| error.to_string())?;
    let api_key = connections
        .iter()
        .find_map(|connection| {
            let data: Value = serde_json::from_str(&connection.data).ok()?;
            data.get("apiKey")
                .and_then(Value::as_str)
                .or_else(|| data.get("accessToken").and_then(Value::as_str))
                .filter(|key| !key.is_empty())
                .map(str::to_owned)
        })
        .ok_or_else(|| {
            format!(
                "No {} connection found",
                if provider == "deepgram" {
                    "Deepgram"
                } else {
                    "Inworld"
                }
            )
        })?;
    let cache_key = format!("{provider}:{api_key}");
    if let Some(voices) = cached_voices(&cache_key) {
        return Ok(voices);
    }
    let (url, scheme) = if provider == "deepgram" {
        ("https://api.deepgram.com/v1/models", "Token")
    } else {
        ("https://api.inworld.ai/tts/v1/voices", "Basic")
    };
    let response = state
        .http
        .get(url)
        .header("authorization", format!("{scheme} {api_key}"))
        .send()
        .await
        .map_err(|error| error.to_string())?;
    let status = response.status();
    let body = response_bytes(response).await?;
    if !status.is_success() {
        return Err(format!(
            "{} API {}: {}",
            if provider == "deepgram" {
                "deepgram"
            } else {
                "Inworld"
            },
            status.as_u16(),
            String::from_utf8_lossy(&body).trim()
        ));
    }
    let data: Value = serde_json::from_slice(&body).map_err(|error| error.to_string())?;
    if provider == "deepgram" {
        let mut voices = Vec::new();
        for model in data
            .get("tts")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let id = model
                .get("canonical_name")
                .and_then(Value::as_str)
                .filter(|name| !name.is_empty())
                .or_else(|| model.get("name").and_then(Value::as_str))
                .unwrap_or_default();
            let name = model
                .get("name")
                .and_then(Value::as_str)
                .filter(|name| !name.is_empty())
                .unwrap_or(id);
            let langs = model
                .get("languages")
                .and_then(Value::as_array)
                .filter(|langs| !langs.is_empty());
            let fallback = id
                .rsplit_once('-')
                .map(|(_, lang)| lang)
                .filter(|lang| !lang.is_empty())
                .unwrap_or("en");
            let languages = langs
                .map(|langs| langs.iter().filter_map(Value::as_str).collect::<Vec<_>>())
                .unwrap_or_else(|| vec![fallback]);
            let gender = model
                .get("metadata")
                .and_then(|metadata| metadata.get("tags"))
                .and_then(Value::as_array)
                .and_then(|tags| {
                    tags.iter()
                        .filter_map(Value::as_str)
                        .find(|tag| matches!(*tag, "masculine" | "feminine"))
                })
                .unwrap_or("");
            for lang in languages {
                voices.push(json!({"id":id,"name":name,"locale":lang,"lang":lang,"country":"","countryName":"","langName":language_name(lang),"gender":gender}));
            }
        }
        cache_voices(cache_key, &voices);
        Ok(voices)
    } else {
        let voices = data.get("voices").and_then(Value::as_array).into_iter().flatten().filter_map(|voice| {
            let id = voice.get("voiceId").and_then(Value::as_str).filter(|id| !id.is_empty())
                .or_else(|| voice.get("voice_id").and_then(Value::as_str)).filter(|id| !id.is_empty())?;
            let name = voice.get("name").and_then(Value::as_str).filter(|name| !name.is_empty()).unwrap_or(id);
            let languages = voice.get("languages").and_then(Value::as_array).filter(|langs| !langs.is_empty());
            Some(languages.map(|langs| langs.iter().filter_map(Value::as_str).map(|lang| json!({"id":id,"name":name,"locale":lang,"lang":lang,"country":"","countryName":"","langName":language_name(lang),"gender":""})).collect::<Vec<_>>())
                .unwrap_or_else(|| vec![json!({"id":id,"name":name,"locale":"en","lang":"en","country":"","countryName":"","langName":"English","gender":""})]))
        }).flatten().collect::<Vec<_>>();
        cache_voices(format!("{provider}:{api_key}"), &voices);
        Ok(voices)
    }
}

async fn minimax_voices(
    state: &ApiState,
    provider: &str,
    voice_type: &str,
) -> Result<Vec<Value>, String> {
    let connections = state
        .repo
        .get_provider_connections_in_scope(provider, true, state.client_id())
        .map_err(|error| error.to_string())?;
    let api_key = connections
        .iter()
        .find_map(|connection| {
            let data: Value = serde_json::from_str(&connection.data).ok()?;
            data.get("apiKey")
                .and_then(Value::as_str)
                .or_else(|| data.get("accessToken").and_then(Value::as_str))
                .filter(|key| !key.is_empty())
                .map(str::to_owned)
        })
        .ok_or_else(|| format!("No {provider} connection found"))?;
    let cache_key = format!("{provider}:{api_key}:{voice_type}");
    if let Some(voices) = cached_voices(&cache_key) {
        return Ok(voices);
    }
    let url = if provider == "minimax-cn" {
        "https://api.minimaxi.com/v1/get_voice"
    } else {
        "https://api.minimax.io/v1/get_voice"
    };
    let response = state
        .http
        .post(url)
        .bearer_auth(api_key)
        .json(&json!({"voice_type":voice_type}))
        .send()
        .await
        .map_err(|error| error.to_string())?;
    let status = response.status();
    let body = response_bytes(response).await?;
    let data: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    if !status.is_success() {
        return Err(format!(
            "MiniMax API {}: {}",
            status.as_u16(),
            data.get("message")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| String::from_utf8_lossy(&body).trim().to_owned())
        ));
    }
    let base = data.get("base_resp").or_else(|| data.get("baseResp"));
    if base
        .and_then(|base| base.get("status_code").or_else(|| base.get("statusCode")))
        .and_then(Value::as_i64)
        .is_some_and(|code| code != 0)
    {
        return Err(base
            .and_then(|base| base.get("status_msg").or_else(|| base.get("statusMsg")))
            .and_then(Value::as_str)
            .unwrap_or("MiniMax voice API error")
            .to_owned());
    }
    let mut voices = Vec::new();
    for (field, label) in [
        ("system_voice", "System"),
        ("voice_cloning", "Cloned"),
        ("voice_generation", "Generated"),
        ("music_generation", "Music"),
    ] {
        for voice in data
            .get(field)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let Some(id) = voice
                .get("voice_id")
                .or_else(|| voice.get("voiceId"))
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
            else {
                continue;
            };
            let name = voice
                .get("voice_name")
                .or_else(|| voice.get("voiceName"))
                .and_then(Value::as_str)
                .filter(|name| !name.is_empty())
                .unwrap_or(id);
            let system = field == "system_voice";
            let lang = if system {
                id.split('_')
                    .next()
                    .filter(|lang| !lang.is_empty())
                    .unwrap_or("Custom")
            } else {
                "Custom"
            };
            let display = if system {
                name.to_owned()
            } else {
                format!("{name} · {label}")
            };
            voices.push(json!({"id":id,"name":display,"locale":lang,"lang":lang,"country":"","countryName":"","langName":lang,"gender":""}));
        }
    }
    cache_voices(cache_key, &voices);
    Ok(voices)
}

/// The key and data of the first account of `provider`, or of the one that holds `wanted`.
pub(super) fn voice_account(state: &ApiState, provider: &str, wanted: Option<&str>) -> Result<Option<(String, Value)>, String> {
    Ok(state
        .repo
        .get_provider_connections_in_scope(provider, true, state.client_id())
        .map_err(|error| error.to_string())?
        .into_iter()
        .find_map(|connection| {
            let data: Value = serde_json::from_str(&connection.data).ok()?;
            let key = super::super::stt::credential(&data).to_owned();
            (!key.is_empty() && wanted.is_none_or(|wanted| wanted == key)).then_some((key, data))
        }))
}

async fn vendor_voices(state: &ApiState, provider: &str) -> Result<Vec<Value>, String> {
    use super::super::{forward_conn::connection_client, speech_vendors};
    let (key, data) = voice_account(state, provider, None)?.ok_or_else(|| format!("No {provider} connection found"))?;
    let cache_key = format!("{provider}:{key}");
    if let Some(voices) = cached_voices(&cache_key) {
        return Ok(voices);
    }
    let url = speech_vendors::voices_url(provider, &data);
    let request = connection_client(state, provider, &data, false, &url)?.get(&url);
    let response = speech_vendors::authorized(provider, request, &key)
        .send()
        .await
        .map_err(|error| error.without_url().to_string())?;
    let status = response.status();
    let body = response_bytes(response).await?;
    if !status.is_success() {
        return Err(format!("{provider} voices fetch failed: {}", status.as_u16()));
    }
    let answer: Value = serde_json::from_slice(&body).map_err(|error| error.to_string())?;
    let voices = speech_vendors::voice_rows(provider, &answer);
    cache_voices(cache_key, &voices);
    Ok(voices)
}

async fn elevenlabs_voices(
    state: &ApiState,
    requested_key: Option<&str>,
) -> Result<Vec<Value>, String> {
    let requested_key = requested_key.filter(|key| !key.is_empty());
    let (api_key, data) = voice_account(state, "elevenlabs", requested_key)?
        .unwrap_or_else(|| (requested_key.unwrap_or_default().to_owned(), Value::Null));
    if api_key.is_empty() {
        return Err("ElevenLabs API key required".into());
    }
    let cache_key = format!("elevenlabs:{api_key}");
    if let Some(voices) = cached_voices(&cache_key) {
        return Ok(voices);
    }
    let response = state
        .http
        .get(elevenlabs_voices_url(&data))
        .header("xi-api-key", api_key)
        .header("content-type", "application/json")
        .send()
        .await
        .map_err(|error| error.to_string())?;
    let status = response.status();
    let bytes = response_bytes(response).await?;
    if !status.is_success() {
        return Err(format!(
            "ElevenLabs voices fetch failed: {}",
            status.as_u16()
        ));
    }
    let data: Value = serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
    // ElevenLabs refuses a professional voice that no model was trained for.
    let speaks = |voice: &&Value| {
        voice["category"] != "professional"
            || voice.pointer("/fine_tuning/state").and_then(Value::as_object).is_none_or(|state| state.values().any(|state| state == "fine_tuned"))
    };
    let voices = data.get("voices").and_then(Value::as_array).into_iter().flatten().filter(speaks).map(|voice| {
        let labels = voice.get("labels").and_then(Value::as_object);
        let locale = labels.and_then(|labels| labels.get("language")).and_then(Value::as_str).filter(|lang| !lang.is_empty()).unwrap_or("en");
        let lang = locale.split('-').next().unwrap_or(locale);
        let mut normalized = json!({"id":voice.get("voice_id"),"name":voice.get("name"),"locale":locale,"lang":lang,
            "country":"","countryName":"","langName":language_name(lang),"gender":labels.and_then(|labels| labels.get("gender")).and_then(Value::as_str).unwrap_or("")});
        for (name, value) in [
            ("category", voice.get("category")),
            ("description", voice.get("description")),
            ("preview_url", voice.get("preview_url")),
            ("accent", labels.and_then(|labels| labels.get("accent"))),
        ] {
            if let Some(value) = value.filter(|value| !value.is_null()) {
                normalized[name] = value.clone();
            }
        }
        normalized
    }).collect::<Vec<_>>();
    cache_voices(cache_key, &voices);
    Ok(voices)
}

async fn response_bytes(mut response: reqwest::Response) -> Result<Vec<u8>, String> {
    if response
        .content_length()
        .is_some_and(|length| length > MAX_VOICE_RESPONSE_BYTES as u64)
    {
        return Err("voice provider response too large".into());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|error| error.to_string())? {
        if body.len().saturating_add(chunk.len()) > MAX_VOICE_RESPONSE_BYTES {
            return Err("voice provider response too large".into());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

pub(super) fn gemini_voices() -> Vec<Value> {
    const NAMES: &[(&str, &str)] = &[
        ("Zephyr", "Female"),
        ("Puck", "Male"),
        ("Charon", "Male"),
        ("Kore", "Female"),
        ("Fenrir", "Male"),
        ("Leda", "Female"),
        ("Orus", "Male"),
        ("Aoede", "Female"),
        ("Callirrhoe", "Female"),
        ("Autonoe", "Female"),
        ("Enceladus", "Male"),
        ("Iapetus", "Male"),
        ("Umbriel", "Male"),
        ("Algieba", "Male"),
        ("Despina", "Female"),
        ("Erinome", "Female"),
        ("Algenib", "Male"),
        ("Rasalgethi", "Male"),
        ("Laomedeia", "Female"),
        ("Achernar", "Female"),
        ("Alnilam", "Male"),
        ("Schedar", "Male"),
        ("Gacrux", "Female"),
        ("Pulcherrima", "Female"),
        ("Achird", "Male"),
        ("Zubenelgenubi", "Male"),
        ("Vindemiatrix", "Female"),
        ("Sadachbia", "Male"),
        ("Sadaltager", "Male"),
        ("Sulafat", "Female"),
    ];
    NAMES.iter().map(|(name, gender)| json!({"id":name,"name":name,"locale":"en","lang":"en","country":"","countryName":"","langName":"English","gender":gender})).collect()
}

fn local_voices() -> Vec<Value> {
    if let Some(voices) = cached_voices("local-device") {
        return voices;
    }
    let Ok(output) = Command::new("say").args(["-v", "?"]).output() else {
        return Vec::new();
    };
    let voices = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let (name, rest) = line.split_once("  ")?;
            let locale = rest.split_whitespace().next()?;
            let (lang, country) = locale.split_once('_')?;
            Some(json!({"id":name.trim(),"name":name.trim(),"locale":locale.replace('_', "-"),"lang":lang,"country":country,
                "countryName":country_name(country, lang),"langName":language_name(lang),"gender":""}))
        })
        .collect::<Vec<_>>();
    cache_voices("local-device".into(), &voices);
    voices
}

pub(super) fn group_voices(voices: Vec<Value>) -> Value {
    let mut groups = BTreeMap::<String, Value>::new();
    for voice in &voices {
        let lang = voice
            .get("lang")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let group = groups
            .entry(lang.to_owned())
            .or_insert_with(|| json!({"code":lang,"name":voice.get("langName"),"voices":[]}));
        if let Some(group_voices) = group.get_mut("voices").and_then(Value::as_array_mut) {
            group_voices.push(voice.clone());
        }
    }
    let mut languages = groups.values().cloned().collect::<Vec<_>>();
    languages.sort_by(|left, right| left["name"].as_str().cmp(&right["name"].as_str()));
    json!({"voices":voices,"languages":languages,"byLang":groups})
}

pub(in crate::media) fn language_name(language: &str) -> &str {
    match language {
        "multi" => "Every language",
        "or" => "Odia",
        "as" => "Assamese",
        "en" => "English",
        "fr" => "French",
        "de" => "German",
        "es" => "Spanish",
        "it" => "Italian",
        "pt" => "Portuguese",
        "ja" => "Japanese",
        "ko" => "Korean",
        "zh" => "Chinese",
        "ru" => "Russian",
        "ar" => "Arabic",
        "nl" => "Dutch",
        "pl" => "Polish",
        "tr" => "Turkish",
        "vi" => "Vietnamese",
        "th" => "Thai",
        "id" => "Indonesian",
        "ms" => "Malay",
        "sv" => "Swedish",
        "no" => "Norwegian",
        "da" => "Danish",
        "fi" => "Finnish",
        "cs" => "Czech",
        "el" => "Greek",
        "he" => "Hebrew",
        "hu" => "Hungarian",
        "ro" => "Romanian",
        "sk" => "Slovak",
        "uk" => "Ukrainian",
        "bg" => "Bulgarian",
        "hr" => "Croatian",
        "ca" => "Catalan",
        "sr" => "Serbian",
        "sl" => "Slovenian",
        "lt" => "Lithuanian",
        "lv" => "Latvian",
        "et" => "Estonian",
        "is" => "Icelandic",
        "fa" => "Persian",
        "ur" => "Urdu",
        "bn" => "Bengali",
        "ta" => "Tamil",
        "te" => "Telugu",
        "mr" => "Marathi",
        "gu" => "Gujarati",
        "kn" => "Kannada",
        "ml" => "Malayalam",
        "pa" => "Punjabi",
        "si" => "Sinhala",
        "ne" => "Nepali",
        "km" => "Khmer",
        "my" => "Burmese",
        "mn" => "Mongolian",
        "am" => "Amharic",
        "sw" => "Swahili",
        "af" => "Afrikaans",
        "cy" => "Welsh",
        "ga" => "Irish",
        "mt" => "Maltese",
        "sq" => "Albanian",
        "az" => "Azerbaijani",
        "kk" => "Kazakh",
        "uz" => "Uzbek",
        "bs" => "Bosnian",
        "mk" => "Macedonian",
        "tl" => "Filipino",
        "zu" => "Zulu",
        "yo" => "Yoruba",
        "ig" => "Igbo",
        "ha" => "Hausa",
        "so" => "Somali",
        _ => language,
    }
}

pub(super) fn country_name<'a>(country: &'a str, language: &'a str) -> &'a str {
    match country {
        "US" => "United States",
        "GB" => "United Kingdom",
        "AU" => "Australia",
        "CA" => "Canada",
        "IN" => "India",
        "IE" => "Ireland",
        "NZ" => "New Zealand",
        "PH" => "Philippines",
        "SG" => "Singapore",
        "ZA" => "South Africa",
        "FR" => "France",
        "DE" => "Germany",
        "ES" => "Spain",
        "MX" => "Mexico",
        "JP" => "Japan",
        "KR" => "South Korea",
        "CN" => "China",
        "TW" => "Taiwan",
        "BR" => "Brazil",
        "CH" => "Switzerland",
        "BE" => "Belgium",
        "AT" => "Austria",
        "AR" => "Argentina",
        "CO" => "Colombia",
        "CL" => "Chile",
        "PE" => "Peru",
        "VE" => "Venezuela",
        "PT" => "Portugal",
        "HK" => "Hong Kong",
        "MO" => "Macao",
        "NL" => "Netherlands",
        "SE" => "Sweden",
        "NO" => "Norway",
        "DK" => "Denmark",
        "FI" => "Finland",
        "PL" => "Poland",
        "TR" => "Turkey",
        "VN" => "Vietnam",
        "TH" => "Thailand",
        "ID" => "Indonesia",
        "MY" => "Malaysia",
        "AE" => "United Arab Emirates",
        "EG" => "Egypt",
        "IL" => "Israel",
        "GR" => "Greece",
        "CZ" => "Czechia",
        "HU" => "Hungary",
        "RO" => "Romania",
        "UA" => "Ukraine",
        "HR" => "Croatia",
        "SK" => "Slovakia",
        "SI" => "Slovenia",
        "BG" => "Bulgaria",
        "RS" => "Serbia",
        "LT" => "Lithuania",
        "LV" => "Latvia",
        "EE" => "Estonia",
        "IS" => "Iceland",
        "KE" => "Kenya",
        "NG" => "Nigeria",
        "TZ" => "Tanzania",
        "PK" => "Pakistan",
        "BD" => "Bangladesh",
        "LK" => "Sri Lanka",
        "NP" => "Nepal",
        "KH" => "Cambodia",
        "SA" => "Saudi Arabia",
        "QA" => "Qatar",
        "KW" => "Kuwait",
        "CY" => "Cyprus",
        "MT" => "Malta",
        "LU" => "Luxembourg",
        "BN" => "Brunei",
        "BY" => "Belarus",
        "GE" => "Georgia",
        "AM" => "Armenia",
        "AZ" => "Azerbaijan",
        "KZ" => "Kazakhstan",
        "UZ" => "Uzbekistan",
        "MM" => "Myanmar",
        "LA" => "Laos",
        "ZW" => "Zimbabwe",
        "GH" => "Ghana",
        "CM" => "Cameroon",
        "CI" => "Ivory Coast",
        "SN" => "Senegal",
        "MA" => "Morocco",
        "DZ" => "Algeria",
        "TN" => "Tunisia",
        "JO" => "Jordan",
        "LB" => "Lebanon",
        "BH" => "Bahrain",
        "OM" => "Oman",
        "YE" => "Yemen",
        "IR" => "Iran",
        "AF" => "Afghanistan",
        "IT" => "Italy",
        "RU" => "Russia",
        _ if country.is_empty() => language,
        _ => country,
    }
}

pub(super) fn error(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({"error":{"message":message.into()}}))).into_response()
}

#[cfg(test)]
mod tests {
    use super::{ELEVENLABS_VOICES_URL_OVERRIDE, VOICE_CACHE, group_voices};
    use crate::media::test_support::{call, state};
    use axum::{Router, body::Body, http::{Request, StatusCode}, routing::get};
    use serde_json::{Value, json};
    use std::cell::RefCell;

    thread_local! {
        static EDGE_URL: RefCell<Option<String>> = const { RefCell::new(None) };
    }

    thread_local! {
        static ELEVENLABS_URL: RefCell<Option<String>> = const { RefCell::new(None) };
    }

    pub(super) fn forced_edge_url() -> Option<String> {
        EDGE_URL.with(|url| url.borrow().clone())
    }

    fn elevenlabs_url(url: String) -> impl Drop {
        struct Restore;
        impl Drop for Restore {
            fn drop(&mut self) {
                ELEVENLABS_VOICES_URL_OVERRIDE.with(|forced| *forced.borrow_mut() = None);
                VOICE_CACHE.lock().unwrap().retain(|key, _| !key.starts_with("elevenlabs:"));
            }
        }
        VOICE_CACHE.lock().unwrap().retain(|key, _| !key.starts_with("elevenlabs:"));
        ELEVENLABS_VOICES_URL_OVERRIDE.with(|forced| *forced.borrow_mut() = Some(url));
        Restore
    }

    /// Aims the Edge voice list at a fake and clears the process-wide cache around the test.
    struct EdgeFake;

    impl EdgeFake {
        fn new(url: String) -> Self {
            VOICE_CACHE.lock().unwrap().remove("edge");
            EDGE_URL.with(|forced| *forced.borrow_mut() = Some(url));
            Self
        }
    }

    impl Drop for EdgeFake {
        fn drop(&mut self) {
            EDGE_URL.with(|forced| *forced.borrow_mut() = None);
            VOICE_CACHE.lock().unwrap().remove("edge");
        }
    }

    async fn get_voices(state: &crate::ApiState, query: &str) -> (StatusCode, Value) {
        let request = Request::builder()
            .uri(format!("/audio/voices{query}"))
            .body(Body::empty())
            .unwrap();
        let (status, _, bytes) = call(crate::media::audio::routes(), state, request).await;
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    // go: internal/handlers/media/voices_test.go::TestHandleAudioVoices_EdgeTTS
    #[tokio::test]
    async fn edge_tts_voices_are_normalized_filtered_and_grouped() {
        let address = crate::media::test_support::serve(Router::new().route(
            "/list",
            get(|| async {
                (
                    [("content-type", "application/json")],
                    r#"[
                        {"ShortName":"en-US-AriaNeural","FriendlyName":"Microsoft Aria Online (Natural) - English (United States)","Locale":"en-US","Gender":"Female"},
                        {"ShortName":"en-US-GuyNeural","FriendlyName":"Microsoft Guy Online (Natural) - English (United States)","Locale":"en-US","Gender":"Male"},
                        {"ShortName":"fr-FR-DeniseNeural","FriendlyName":"Microsoft Denise Online (Natural) - French (France)","Locale":"fr-FR","Gender":"Female"}
                    ]"#,
                )
            }),
        ))
        .await;
        let _fake = EdgeFake::new(format!("http://{address}/list"));
        let (_dir, state) = state();
        let (status, body) = get_voices(&state, "?lang=en").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let voices = body["voices"].as_array().unwrap();
        assert_eq!(voices.len(), 2, "expected 2 voices after lang=en filter: {voices:?}");
        assert_eq!(voices[0]["name"], "Aria (English (United States)", "name normalization wrong");
        assert!(
            voices[0]["langName"] == "English" && voices[0]["countryName"] == "United States",
            "names wrong: {}",
            voices[0]
        );
        let languages = body["languages"].as_array().unwrap();
        assert!(languages.len() == 1 && languages[0]["code"] == "en", "expected single en language group: {languages:?}");
        assert_eq!(
            body["byLang"]["en"]["voices"].as_array().map(Vec::len),
            Some(2),
            "expected 2 voices in en group"
        );
    }

    // go: internal/handlers/media/extras_endpoints_test.go::TestHandleAudioVoices_unknownProvider
    #[tokio::test]
    async fn voices_for_an_unknown_provider_are_not_found() {
        let (_dir, state) = state();
        let request = Request::builder().uri("/v1/audio/voices?provider=nonexistent").body(Body::empty()).unwrap();
        let (status, _, bytes) = call(crate::media::audio::routes(), &state, request).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{}", String::from_utf8_lossy(&bytes));
    }

    // go: internal/handlers/media/extras_endpoints_test.go::TestHandleAudioVoices_missingProvider
    #[tokio::test]
    async fn voices_api_requires_provider() {
        let (_dir, state) = state();
        let request = Request::builder().uri("/v1/audio/voices").body(Body::empty()).unwrap();
        let (status, _, _) = call(crate::media::audio::routes(), &state, request).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    // go: internal/handlers/media/extras_endpoints_test.go::TestHandleAudioVoices_elevenlabs
    #[tokio::test]
    async fn elevenlabs_voice_list_returns_upstream_voices() {
        let seen = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let capture = seen.clone();
        let address = crate::media::test_support::serve(Router::new().route("/voices", get(move |headers: axum::http::HeaderMap| {
            let capture = capture.clone();
            async move {
                *capture.lock().unwrap() = headers.get("xi-api-key").and_then(|value| value.to_str().ok()).unwrap_or_default().to_owned();
                ([ ("content-type", "application/json") ], r#"{"voices":[{"voice_id":"21m00Tcm4TlvDq8ikWAM","name":"Rachel"},
                    {"voice_id":"tuned","category":"professional","fine_tuning":{"state":{"eleven_v4":"fine_tuned"}}},
                    {"voice_id":"untuned","category":"professional","fine_tuning":{"state":{}}}]}"#)
            }
        }))).await;
        let _url = elevenlabs_url(format!("http://{address}/voices"));
        let (_dir, state) = state();
        let request = Request::builder().uri("/v1/audio/voices?provider=elevenlabs&apiKey=key-c16").body(Body::empty()).unwrap();
        let (status, _, bytes) = call(crate::media::audio::routes(), &state, request).await;
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(*seen.lock().unwrap(), "key-c16");
        let ids: Vec<_> = body["voices"].as_array().unwrap().iter().map(|voice| voice["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["21m00Tcm4TlvDq8ikWAM", "tuned"], "an untrained voice cannot speak");
    }

    // go: internal/handlers/media/voices_test.go::TestHandleAudioVoices_DeepgramNoConnection
    #[tokio::test]
    async fn deepgram_voices_without_a_connection_answer_502() {
        let (_dir, state) = state();
        let (status, body) = get_voices(&state, "?provider=deepgram").await;
        assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
        assert_eq!(body["error"]["message"], "No Deepgram connection found");
    }

    // go: internal/handlers/media/voices_test.go::TestHandleAudioVoices_UnsupportedProvider
    #[tokio::test]
    async fn unsupported_voice_provider_answers_400() {
        let (_dir, state) = state();
        let (status, body) = get_voices(&state, "?provider=nonexistent").await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"]["message"], "Provider 'nonexistent' does not support voice listing");
    }

    // go: internal/handlers/media/voices_test.go::TestHandleAudioVoices_MinimaxNoConnection
    #[tokio::test]
    async fn minimax_voices_without_a_connection_answer_502() {
        let (_dir, state) = state();
        let (status, body) = get_voices(&state, "?provider=minimax").await;
        assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    }

    #[test]
    fn groups_and_filters_keep_voice_wire_fields() {
        let voices = vec![
            json!({"id":"Aria","lang":"en","langName":"English"}),
            json!({"id":"Luca","lang":"it","langName":"Italian"}),
        ];
        let response = group_voices(voices);
        assert_eq!(response["voices"].as_array().map(Vec::len), Some(2));
        assert_eq!(response["languages"][0]["code"], "en");
        assert_eq!(response["byLang"]["it"]["voices"][0]["id"], "Luca");
    }
}
