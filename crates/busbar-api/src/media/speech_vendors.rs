//! Speech to text and text to speech of Soniox, Smallest AI and Sarvam. Each takes one key and a
//! plain HTTP request; what differs is the address, the field names and the shape of the answer.

use std::time::{Duration, Instant};

use axum::{Json, http::StatusCode, response::{IntoResponse, Response}};
use busbar_chat::egress_client::EgressClient;
use busbar_db::repo::ProviderConnection;
use serde_json::{Map, Value, json};

use super::{
    audio::connection_root,
    error_json::json_error,
    forward_conn::connection_client,
    stt::{self, Form, SttError, credential, finish_success, key_terms, lock_on_failure, rotation},
    tts::{attempt_error, rotate, tts_response},
};
use crate::ApiState;

const SONIOX_POLL: Duration = Duration::from_millis(400);
const SONIOX_DEADLINE: Duration = Duration::from_secs(600);

/// The provider's address without a path. A key belongs to one region: a base URL names it, or
/// the region chosen for the account.
pub(crate) fn root(provider: &str, data: &Value) -> String {
    if let Some(base) = connection_root(data) {
        let base = base.split("/v1").next().unwrap_or(base);
        return base.strip_suffix("/waves").unwrap_or(base).to_owned();
    }
    let region = [data.get("region"), data.pointer("/providerSpecificData/region")]
        .into_iter()
        .flatten()
        .find_map(Value::as_str)
        .unwrap_or_default();
    match (provider, region) {
        ("soniox", "eu" | "in" | "jp") => format!("https://api.{region}.soniox.com"),
        ("soniox", _) => "https://api.soniox.com".into(),
        ("elevenlabs", "eu" | "in") => format!("https://api.{region}.residency.elevenlabs.io"),
        ("elevenlabs", _) => "https://api.elevenlabs.io".into(),
        ("smallest", _) => "https://api.smallest.ai".into(),
        _ => "https://api.sarvam.ai".into(),
    }
}

pub(super) fn authorized(provider: &str, request: reqwest::RequestBuilder, key: &str) -> reqwest::RequestBuilder {
    if provider == "sarvam" {
        request.header("api-subscription-key", key)
    } else {
        request.bearer_auth(key)
    }
}

/// `hi-IN` as `hi`.
fn primary(language: &str) -> &str {
    language.split(['-', '_']).next().unwrap_or(language)
}

/// Sarvam's spelling of a language, `hi-IN` for `hi`; `None` lets it detect the language.
pub(super) fn sarvam_language(language: &str) -> Option<String> {
    match primary(language.trim()).to_ascii_lowercase().as_str() {
        "" | "auto" | "unknown" | "multi" => None,
        // Several languages: Sarvam takes one, so it detects them.
        several if several.contains(',') => None,
        "or" => Some("od-IN".to_owned()),
        code => Some(format!("{code}-IN")),
    }
}

fn error_message(raw: &[u8]) -> String {
    let parsed = serde_json::from_slice::<Value>(raw).unwrap_or(Value::Null);
    ["/error/message", "/error/0/message", "/error_message", "/message", "/error"]
        .into_iter()
        .find_map(|path| parsed.pointer(path).and_then(Value::as_str))
        .map_or_else(
            || String::from_utf8_lossy(&raw[..raw.len().min(500)]).trim().to_owned(),
            str::to_owned,
        )
}

/// Sends one request of an attempt. A refusal carries the provider's status and message, and
/// stops the rotation when every account would meet it.
async fn answer(
    state: &ApiState,
    connection: &ProviderConnection,
    model: &str,
    request: reqwest::RequestBuilder,
) -> Result<Vec<u8>, SttError> {
    let failed = |error: reqwest::Error| {
        SttError::bad_gateway(format!("{} request failed: {}", connection.provider, error.without_url()))
    };
    let response = authorized(&connection.provider, request, credential(&connection_data(connection)))
        .send()
        .await
        .map_err(failed)?;
    let status = response.status();
    let raw = response.bytes().await.map_err(failed)?;
    if status.is_success() {
        return Ok(raw.to_vec());
    }
    let message = error_message(&raw);
    let retryable = lock_on_failure(state, connection, model, status.as_u16(), &message, &raw);
    let error = SttError::new(status.as_u16(), message);
    Err(if retryable { error } else { error.stopping() })
}

fn connection_data(connection: &ProviderConnection) -> Value {
    serde_json::from_str(&connection.data).unwrap_or(Value::Null)
}

fn parsed(raw: &[u8]) -> Result<Value, SttError> {
    serde_json::from_slice(raw).map_err(|_| SttError::bad_gateway("the provider answered with invalid JSON"))
}

// ------------------------------------------------------------ text to speech

struct SpeechCall {
    payload: Value,
    ext: &'static str,
    mime: &'static str,
}

/// The provider's name for a format, with ours and its media type.
fn codec(provider: &str, format: &str) -> Option<(&'static str, &'static str, &'static str)> {
    Some(match (provider, format) {
        (_, "mp3") => ("mp3", "mp3", "audio/mpeg"),
        (_, "wav") => ("wav", "wav", "audio/wav"),
        ("soniox", "pcm") => ("pcm_s16le", "pcm", "audio/pcm"),
        ("sarvam", "pcm") => ("linear16", "pcm", "audio/pcm"),
        ("smallest", "pcm") => ("pcm", "pcm", "audio/pcm"),
        ("soniox", "ulaw") => ("pcm_mulaw", "ulaw", "audio/basic"),
        ("sarvam", "ulaw") => ("mulaw", "ulaw", "audio/basic"),
        ("smallest", "ulaw") => ("ulaw", "ulaw", "audio/basic"),
        ("soniox", "alaw") => ("pcm_alaw", "alaw", "audio/alaw"),
        (_, "alaw") => ("alaw", "alaw", "audio/alaw"),
        ("soniox" | "sarvam", "opus") => ("opus", "opus", "audio/opus"),
        ("soniox" | "sarvam", "aac") => ("aac", "aac", "audio/aac"),
        ("soniox" | "sarvam", "flac") => ("flac", "flac", "audio/flac"),
        _ => return None,
    })
}

fn speech_call(provider: &str, model: &str, model_voice: &str, request: &Value) -> Result<SpeechCall, String> {
    let text = |name: &str| {
        request
            .get(name)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
    };
    let input = request["input"].as_str().unwrap_or_default();
    let voice = text("voice")
        .filter(|voice| !matches!(*voice, "alloy" | "default"))
        .or(Some(model_voice).filter(|voice| !voice.is_empty()));
    let language = text("language").map(primary);
    let format = text("response_format").filter(|format| *format != "json").unwrap_or("mp3");
    let (codec, ext, mime) =
        codec(provider, format).ok_or_else(|| format!("{provider} has no '{format}' output, use mp3 or wav"))?;
    let (mut payload, own): (Value, &[&str]) = match provider {
        "soniox" => {
            // Soniox insists on a language. Hindi text is told by its script.
            let spoken = language.filter(|code| *code != "auto").unwrap_or_else(|| {
                if input.chars().any(|c| ('\u{900}'..='\u{97f}').contains(&c)) { "hi" } else { "en" }
            });
            (
                json!({"model": model, "text": input, "voice": voice.unwrap_or("Adrian"), "language": spoken, "audio_format": codec}),
                &["speed", "reduce_silence", "sample_rate", "bitrate"],
            )
        }
        "smallest" => {
            let mut payload = json!({"model": model, "text": input, "voice_id": voice.unwrap_or("meher"), "output_format": codec, "sample_rate": 24_000});
            if let Some(language) = language {
                payload["language"] = json!(language);
            }
            (payload, &["speed", "sample_rate", "pronunciation_dicts"])
        }
        _ => {
            // Sarvam's own default of 22050 Hz cannot be written as Opus.
            let mut payload = json!({"model": model, "text": input, "output_audio_codec": codec, "speech_sample_rate": 24_000});
            if let Some(voice) = voice {
                payload["speaker"] = json!(voice);
            }
            if let Some(language) = language.and_then(sarvam_language) {
                payload["language_code"] = json!(language);
            }
            if let Some(speed) = request.get("speed").filter(|speed| !speed.is_null()) {
                payload["pace"] = speed.clone();
            }
            (
                payload,
                &["temperature", "speech_sample_rate", "enable_preprocessing", "dict_id", "pitch", "loudness", "output_audio_bitrate"],
            )
        }
    };
    for name in own {
        if let Some(value) = request.get(*name).filter(|value| !value.is_null()) {
            payload[*name] = value.clone();
        }
    }
    Ok(SpeechCall { payload, ext, mime })
}

/// A WAV that was streamed carries no lengths; players need them once it is a whole file.
fn complete_wav(audio: &mut [u8]) {
    if audio.len() < 44 || !audio.starts_with(b"RIFF\xff\xff\xff\xff") || &audio[36..40] != b"data" {
        return;
    }
    let size = u32::try_from(audio.len()).unwrap_or(u32::MAX);
    audio[4..8].copy_from_slice(&(size - 8).to_le_bytes());
    audio[40..44].copy_from_slice(&(size - 44).to_le_bytes());
}

/// The one file in Sarvam's answer that is not streamed.
fn whole_file(answer: &[u8]) -> Result<Vec<u8>, SttError> {
    use base64::Engine;
    parsed(answer)?["audios"][0]
        .as_str()
        .and_then(|audio| base64::engine::general_purpose::STANDARD.decode(audio).ok())
        .ok_or_else(|| SttError::bad_gateway("the provider answered without audio"))
}

/// `model` may name the voice too: `tts-rt-v2/Adrian`.
pub(super) async fn speech(
    state: &ApiState,
    provider: &str,
    model: &str,
    pinned: Option<&str>,
    query: Option<&str>,
    request: &Value,
) -> Response {
    let (model, model_voice) = model.split_once('/').unwrap_or((model, ""));
    let call = match speech_call(provider, model, model_voice, request) {
        Ok(call) => call,
        Err(message) => return json_error(StatusCode::BAD_REQUEST, message),
    };
    let call = &call;
    let requested = request["response_format"].as_str().unwrap_or_default();
    rotate(state, provider, model, pinned, |connection, data| async move {
        let root = root(provider, &data);
        let url = match provider {
            // Every region has a second host for speech: `api.in.` and `tts-rt.in.`.
            "soniox" => format!("{}/tts", root.replacen("://api.", "://tts-rt.", 1)),
            "smallest" => format!("{root}/waves/v1/tts"),
            // Streamed FLAC is several files in a row, of which players play only the first.
            _ if call.ext == "flac" => format!("{root}/text-to-speech"),
            _ => format!("{root}/text-to-speech/stream"),
        };
        if credential(&data).is_empty() {
            return Err(attempt_error(401, format!("no API key found for {provider}"), true));
        }
        super::meter::note_connection(&connection);
        let client = connection_client(state, provider, &data, false, &url)
            .map_err(|message| attempt_error(502, message, true))?;
        let mut audio = answer(state, &connection, model, client.post(&url).json(&call.payload))
            .await
            .and_then(|audio| if provider == "sarvam" && call.ext == "flac" { whole_file(&audio) } else { Ok(audio) })
            .map_err(|error| attempt_error(error.status.as_u16(), error.message, !error.stop))?;
        complete_wav(&mut audio);
        finish_success(state, &connection, model);
        Ok(tts_response(query, requested, audio, call.mime, call.ext))
    })
    .await
}

// ------------------------------------------------------------ speech to text

pub(super) async fn transcribe(
    state: &ApiState,
    provider: &str,
    body: &[u8],
    content_type: &str,
    model: &str,
    pinned: Option<&str>,
) -> Result<Response, SttError> {
    let form = stt::parse_form(body, content_type).await?;
    if form.audio.is_empty() {
        return Err(SttError::new(400, "missing required field: file"));
    }
    let mut last = SttError::new(404, format!("no active connections for provider: {provider}"));
    for connection in rotation(state, provider, "stt", pinned, model)? {
        let data = connection_data(&connection);
        if credential(&data).is_empty() {
            last = SttError::new(401, format!("no API key found for {provider}"));
            continue;
        }
        super::meter::note_connection(&connection);
        let root = root(provider, &data);
        let outcome = match connection_client(state, provider, &data, false, &root) {
            Err(message) => Err(SttError::bad_gateway(message)),
            Ok(client) => match provider {
                "soniox" => soniox(state, &connection, client, root, model, &form).await,
                "smallest" => smallest(state, &connection, &client, &root, model, &form).await,
                _ => sarvam(state, &connection, &client, &root, model, &form).await,
            },
        };
        match outcome {
            Ok((text, details)) => {
                finish_success(state, &connection, model);
                let format = form.field("response_format");
                if format == "text" || details.is_empty() {
                    return Ok(stt::transcript_response(&text, format));
                }
                let mut envelope = details;
                envelope.insert("text".into(), json!(text));
                return Ok(Json(Value::Object(envelope)).into_response());
            }
            Err(error) if error.stop || pinned.is_some() => return Err(error),
            Err(error) => last = error,
        }
    }
    Err(last)
}

type Transcript = (String, Map<String, Value>);

async fn sarvam(
    state: &ApiState,
    connection: &ProviderConnection,
    client: &EgressClient,
    root: &str,
    model: &str,
    form: &Form,
) -> Result<Transcript, SttError> {
    // Sarvam refuses a part without an audio type; the file name decides when the client sent none.
    let mime = if form.audio_type.starts_with("audio/") || form.audio_type.starts_with("video/") {
        form.audio_type.as_str()
    } else {
        stt::detect_audio_mime(&form.filename)
    };
    let name = if form.filename.is_empty() { "audio.wav" } else { &form.filename };
    let part = reqwest::multipart::Part::bytes(form.audio.clone())
        .file_name(name.to_owned())
        .mime_str(mime)
        .map_err(|_| SttError::new(400, format!("'{mime}' is not an audio type")))?;
    let mut fields = reqwest::multipart::Form::new().part("file", part).text("model", model.to_owned());
    if let Some(language) = sarvam_language(form.field("language")) {
        fields = fields.text("language_code", language);
    }
    if !form.field("mode").is_empty() {
        fields = fields.text("mode", form.field("mode").to_owned());
    }
    let terms: Vec<&str> = key_terms(form.field("keyterms")).collect();
    if !terms.is_empty() {
        fields = fields.text("keyterms", json!(terms).to_string());
    }
    if form.field("response_format") == "verbose_json" && model.starts_with("saaras") {
        fields = fields.text("timestamp_granularity", "word");
    }
    let request = client.post(format!("{root}/speech-to-text")).multipart(fields);
    let answer = parsed(&answer(state, connection, model, request).await?)?;
    let mut details = Map::new();
    if let Some(language) = answer["language_code"].as_str().filter(|code| !code.is_empty()) {
        details.insert("language".into(), json!(language));
    }
    if let Some(words) = answer["words"].as_array() {
        let words = words.iter().map(|word| json!({"word": word["text"], "start": word["start"], "end": word["end"]}));
        details.insert("words".into(), words.collect());
    }
    Ok((answer["transcript"].as_str().unwrap_or_default().to_owned(), details))
}

/// Deletes the recording at Soniox, also when the client hangs up halfway: it keeps files for
/// 30 days otherwise.
struct SonioxFiles {
    client: EgressClient,
    key: String,
    urls: Vec<String>,
}

impl Drop for SonioxFiles {
    fn drop(&mut self) {
        let (client, key, urls) = (self.client.clone(), std::mem::take(&mut self.key), std::mem::take(&mut self.urls));
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                // The transcription goes first, it refers to the file.
                for url in urls.into_iter().rev() {
                    let deleted = client.delete(&url).bearer_auth(&key).send().await;
                    if !deleted.is_ok_and(|response| response.status().is_success()) {
                        tracing::warn!(tag = "media", "soniox kept a recording that should be deleted");
                    }
                }
            });
        }
    }
}

async fn soniox(
    state: &ApiState,
    connection: &ProviderConnection,
    client: EgressClient,
    root: String,
    model: &str,
    form: &Form,
) -> Result<Transcript, SttError> {
    let created = |raw: Vec<u8>| -> Result<String, SttError> {
        parsed(&raw)?["id"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| SttError::bad_gateway("soniox answered without an id"))
    };
    let mut files = SonioxFiles {
        client: client.clone(),
        key: credential(&connection_data(connection)).to_owned(),
        urls: Vec::new(),
    };
    let name = if form.filename.is_empty() { "audio" } else { &form.filename };
    let part = reqwest::multipart::Part::bytes(form.audio.clone()).file_name(name.to_owned());
    let upload = client
        .post(format!("{root}/v1/files"))
        .multipart(reqwest::multipart::Form::new().part("file", part));
    let file = created(answer(state, connection, model, upload).await?)?;
    files.urls.push(format!("{root}/v1/files/{file}"));

    let detailed = form.field("response_format") == "verbose_json";
    let diarize = form.field("diarize") == "true";
    let mut job = json!({
        "model": model, "file_id": file,
        "enable_language_identification": detailed, "enable_speaker_diarization": diarize,
    });
    let hints: Vec<&str> = key_terms(form.field("language")).map(primary).filter(|code| *code != "auto").collect();
    if !hints.is_empty() {
        job["language_hints"] = json!(hints);
    }
    let terms: Vec<&str> = key_terms(form.field("keyterms")).collect();
    if !terms.is_empty() {
        job["context"]["terms"] = json!(terms);
    }
    if !form.field("prompt").is_empty() {
        job["context"]["text"] = json!(form.field("prompt"));
    }
    let start = client.post(format!("{root}/v1/transcriptions")).json(&job);
    let url = format!("{root}/v1/transcriptions/{}", created(answer(state, connection, model, start).await?)?);
    files.urls.push(url.clone());

    let started = Instant::now();
    loop {
        let job = parsed(&answer(state, connection, model, client.get(&url)).await?)?;
        match job["status"].as_str() {
            Some("completed") => break,
            Some("error") => {
                return Err(SttError::bad_gateway(
                    job["error_message"].as_str().unwrap_or("soniox could not transcribe this audio"),
                ));
            }
            _ if started.elapsed() > SONIOX_DEADLINE => {
                return Err(SttError::new(504, "soniox took longer than 10 minutes"));
            }
            _ => tokio::time::sleep(SONIOX_POLL).await,
        }
    }
    let answer = parsed(&answer(state, connection, model, client.get(format!("{url}/transcript"))).await?)?;
    let mut details = Map::new();
    if detailed || diarize {
        let tokens = answer["tokens"].as_array().map(Vec::as_slice).unwrap_or_default();
        if let Some(language) = tokens.iter().find_map(|token| token["language"].as_str()) {
            details.insert("language".into(), json!(language));
        }
        details.insert("words".into(), Value::Array(soniox_words(tokens)));
    }
    Ok((answer["text"].as_str().unwrap_or_default().trim().to_owned(), details))
}

/// Soniox times pieces of words; a piece that starts with a space starts the next word.
fn soniox_words(tokens: &[Value]) -> Vec<Value> {
    let seconds = |value: &Value| json!(value.as_f64().unwrap_or_default() / 1000.0);
    let mut words: Vec<Value> = Vec::new();
    for token in tokens {
        let text = token["text"].as_str().unwrap_or_default();
        match words.last_mut() {
            Some(word) if !text.starts_with(' ') && word["speaker"] == token["speaker"] => {
                word["word"] = json!(format!("{}{text}", word["word"].as_str().unwrap_or_default()));
                word["end"] = seconds(&token["end_ms"]);
            }
            _ => words.push(json!({
                "word": text.trim_start(), "start": seconds(&token["start_ms"]),
                "end": seconds(&token["end_ms"]), "speaker": token["speaker"],
            })),
        }
    }
    words
}

async fn smallest(
    state: &ApiState,
    connection: &ProviderConnection,
    client: &EgressClient,
    root: &str,
    model: &str,
    form: &Form,
) -> Result<Transcript, SttError> {
    let asked = form.field("language");
    // Which detection a key may use depends on its region: Indian languages with English first,
    // then what Smallest picks itself.
    let languages: &[&str] = match asked {
        "" | "auto" if model == "pulse-pro" => &["en"],
        "" | "auto" => &["multi-indic", ""],
        asked if asked.contains("multi") || asked.contains("indic") => &[asked],
        asked => &[primary(asked)],
    };
    let mut options: Vec<(&str, &str)> = [
        "word_timestamps", "diarize", "redact_pii", "redact_pci", "emotion_detection", "gender_detection",
    ]
    .into_iter()
    .filter(|name| {
        form.field(name) == "true" || (*name == "word_timestamps" && form.field("response_format") == "verbose_json")
    })
    .map(|name| (name, "true"))
    .collect();
    if !form.field("keyterms").is_empty() {
        options.push(("keywords", form.field("keyterms")));
    }
    let mut refusal = SttError::bad_gateway("smallest has no language to use");
    for language in languages {
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("model", model)
            .extend_pairs(&options)
            .extend_pairs(Some(("language", *language)).filter(|(_, language)| !language.is_empty()))
            .finish();
        let request = client
            .post(format!("{root}/waves/v1/stt/?{query}"))
            .header("content-type", "application/octet-stream")
            .body(form.audio.clone());
        match answer(state, connection, model, request).await {
            Ok(raw) => {
                let answer = parsed(&raw)?;
                let mut details = Map::new();
                for name in ["words", "utterances", "gender", "emotions"] {
                    let value = &answer[name];
                    if !value.is_null() && value.as_array().is_none_or(|list| !list.is_empty()) {
                        details.insert(name.into(), value.clone());
                    }
                }
                return Ok((answer["transcription"].as_str().unwrap_or_default().trim().to_owned(), details));
            }
            Err(error) if error.message.contains("not been enabled in this region") => refusal = error,
            Err(error) => return Err(error),
        }
    }
    Err(refusal)
}

// -------------------------------------------------------------------- voices

const SMALLEST_LANGUAGES: [(&str, &str); 31] = [
    ("english", "en"), ("hindi", "hi"), ("spanish", "es"), ("tamil", "ta"), ("kannada", "kn"), ("telugu", "te"),
    ("malayalam", "ml"), ("marathi", "mr"), ("gujarati", "gu"), ("punjabi", "pa"), ("odia", "or"), ("bengali", "bn"),
    ("french", "fr"), ("german", "de"), ("portuguese", "pt"), ("russian", "ru"), ("swedish", "sv"), ("dutch", "nl"),
    ("italian", "it"), ("finnish", "fi"), ("chinese", "zh"), ("greek", "el"), ("norwegian", "no"), ("polish", "pl"),
    ("indonesian", "id"), ("japanese", "ja"), ("arabic", "ar"), ("malay", "ms"), ("turkish", "tr"), ("korean", "ko"),
    ("vietnamese", "vi"),
];

/// The names Sarvam accepts, as its own error message lists them (31 December 2026).
const SARVAM_VOICES: &str = include_str!("sarvam_voices.json");

pub(super) fn sarvam_voices() -> Vec<Value> {
    let models: std::collections::BTreeMap<String, Vec<String>> =
        serde_json::from_str(SARVAM_VOICES).expect("the Sarvam voice list is valid JSON");
    let mut rows = Vec::new();
    for (model, voices) in models.iter().rev() {
        for id in voices {
            // `ishita_en_customer`; the v3 speakers are plain names and speak every language.
            let mut parts = id.splitn(3, '_');
            let name = parts.next().unwrap_or(id);
            let name = format!("{}{}", name[..1].to_uppercase(), &name[1..]);
            let (lang, mixed) = match parts.next() {
                Some("enhi") => ("hi", "English and Hindi, "),
                Some(lang) => (lang, ""),
                None => ("multi", ""),
            };
            let style = parts.next().unwrap_or_default().replace('_', " ");
            rows.push(json!({"id": id, "name": name, "lang": lang, "locale": lang, "langName": super::audio::language_name(lang),
                "gender": "", "model": model, "description": format!("{mixed}{style}")}));
        }
    }
    rows
}

pub(super) fn voices_url(provider: &str, data: &Value) -> String {
    let root = root(provider, data);
    if provider == "soniox" {
        format!("{root}/v1/tts-models")
    } else {
        format!("{root}/waves/v1/lightning-v3.1-pro/get_voices")
    }
}

/// The voice rows of an answer from [`voices_url`]. A Soniox voice speaks every language and is
/// listed once; a Smallest voice is listed under each language Smallest recommends it for.
pub(super) fn voice_rows(provider: &str, answer: &Value) -> Vec<Value> {
    if provider == "soniox" {
        return answer
            .pointer("/models/0/voices")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|voice| {
                json!({"id": voice["id"], "name": voice["id"], "lang": "multi", "locale": "multi", "langName": "Every language",
                    "gender": voice["gender"], "description": voice["description"]})
            })
            .collect();
    }
    let mut rows = Vec::new();
    for voice in answer["voices"].as_array().into_iter().flatten() {
        let tags = &voice["tags"];
        let mut described: Vec<&str> = tags["usecases"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        described.extend(tags["age"].as_str());
        for name in tags["recommendedLanguages"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            let Some((_, code)) = SMALLEST_LANGUAGES.iter().find(|(known, _)| *known == name) else {
                continue;
            };
            let lang_name = format!("{}{}", name[..1].to_uppercase(), &name[1..]);
            rows.push(json!({"id": voice["voiceId"], "name": voice["displayName"], "lang": code, "locale": code, "langName": lang_name,
                "gender": tags["gender"], "accent": tags["accent"], "description": described.join(", ")}));
        }
    }
    rows
}

#[cfg(test)]
#[path = "speech_vendors_test.rs"]
mod tests;
