//! Gemini transcription: the whole-file REST lane (`generateContent` with the
//! audio as an `inlineData` part) and the Live API realtime lane
//! (BidiGenerateContent WebSocket, `inputTranscription` deltas).

use std::{collections::BTreeMap, time::Duration};

use axum::{http::StatusCode, response::Response};
use base64::Engine;
use futures::{SinkExt, StreamExt};
use busbar_db::repo::ProviderConnection;
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::{Message, protocol::frame::coding::CloseCode};

use super::embeddings::{gemini_native_base_from, strip_gemini_provider_prefix};
use super::stt::{
    self, MAX_AUDIO_SECONDS, SttError, TRANSCRIBE_INSTRUCTION, credential, decode_pcm_audio,
    detect_audio_mime, finish_success, first_candidate_text, lock_on_failure, parse_form, rotation,
    transcript_response,
};
use crate::ApiState;

const DEFAULT_MODEL: &str = "gemini-2.5-flash";
const MAX_RESPONSE: usize = 16 << 20;
const SETUP_TIMEOUT: Duration = Duration::from_secs(10);
const TURN_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_TIMEOUT: Duration = Duration::from_secs(300);
/// ~0.5s of 16-bit 16kHz mono PCM.
const CHUNK_BYTES: usize = 16 * 1024;
const SAMPLE_RATE: usize = 16_000;
pub(super) const PCM_MIME: &str = "audio/pcm;rate=16000";
/// Native REST base the Live WebSocket URL is derived from; deliberately not the
/// provider's OpenAI-compatible chat base.
pub(super) const LIVE_REST_BASE: &str = "https://generativelanguage.googleapis.com/v1beta/models";
/// Models that declare the realtime transport marker.
const LIVE_MODELS: [&str; 2] = [
    "gemini-2.5-flash-native-audio-preview-09-17",
    "gemini-3.5-transcribe-live",
];

pub(super) fn is_live_model(model: &str) -> bool {
    LIVE_MODELS.contains(&model)
}

fn target_base(data: &Value) -> String {
    let connection = data
        .get("baseUrl")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let config = busbar_providers::registry::get("gemini")
        .and_then(|config| config.base_url)
        .unwrap_or_default();
    gemini_native_base_from(connection, config)
}

/// `url.PathEscape`: everything but unreserved characters and a few sub-delims is escaped.
fn path_escape(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~$&+=:@".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

// ---------------------------------------------------------------- REST lane

pub(super) async fn transcribe_rest(
    state: &ApiState,
    body: &[u8],
    content_type: &str,
    target_model: &str,
    pinned: Option<&str>,
) -> Result<Response, SttError> {
    let form = parse_form(body, content_type).await?;
    if form.audio.is_empty() {
        return Err(SttError::bad_gateway("missing required field: file"));
    }
    let filename = if form.field("file_name").is_empty() {
        form.field("filename")
    } else {
        form.field("file_name")
    };
    let model = if form.model.is_empty() {
        target_model
    } else {
        &form.model
    };
    let model = if matches!(model, "" | "gemini" | "stt") {
        DEFAULT_MODEL
    } else {
        model
    };
    // The field carries the client spelling (gemini/<model>); the native route
    // addresses the bare id.
    let model = strip_gemini_provider_prefix(model).to_owned();
    let mime = if form.audio_type.trim().is_empty() {
        detect_audio_mime(filename).to_owned()
    } else {
        form.audio_type.trim().to_owned()
    };
    let connections = rotation(state, "gemini", "stt", pinned, &model)?;
    if connections.is_empty() {
        return Err(SttError::bad_gateway("no active connection for gemini"));
    }
    let mut last = None;
    for connection in &connections {
        match try_rest(state, connection, &form, &mime, &model).await {
            Ok(response) => return Ok(response),
            Err(error) => {
                let stop = error.stop || pinned.is_some();
                last = Some(error);
                if stop {
                    break;
                }
            }
        }
    }
    Err(last.unwrap_or_else(|| SttError::bad_gateway("no active connection for gemini")))
}

async fn try_rest(
    state: &ApiState,
    connection: &ProviderConnection,
    form: &stt::Form,
    mime: &str,
    model: &str,
) -> Result<Response, SttError> {
    let data: Value = serde_json::from_str(&connection.data).unwrap_or(Value::Null);
    let key = credential(&data);
    if key.is_empty() {
        return Err(SttError::bad_gateway(format!(
            "no API key found for gemini connection {}",
            connection.id
        )));
    }
    let mut instruction = if form.field("prompt").is_empty() {
        TRANSCRIBE_INSTRUCTION.to_owned()
    } else {
        form.field("prompt").to_owned()
    };
    if !form.field("language").is_empty() {
        instruction.push_str(&format!(" Language: {}.", form.field("language")));
    }
    let payload = json!({
        "contents": [{"role": "user", "parts": [
            {"text": instruction},
            {"inlineData": {
                "mimeType": mime,
                "data": base64::engine::general_purpose::STANDARD.encode(&form.audio),
            }},
        ]}],
        "generationConfig": {"temperature": 0.0},
    });
    let endpoint = format!(
        "{}/models/{}:generateContent",
        target_base(&data),
        path_escape(model)
    );
    crate::media::meter::note_connection(connection);
    let client = super::forward_conn::connection_client(state, &connection.provider, &data, false, &endpoint)
        .map_err(SttError::bad_gateway)?;
    let response = client
        .post(&endpoint)
        .header("Content-Type", "application/json")
        .header("x-goog-api-key", key)
        .body(payload.to_string())
        .send()
        .await
        .map_err(|error| SttError::bad_gateway(format!("gemini stt request failed: {error}")))?;
    let status = response.status().as_u16();
    let raw = response
        .bytes()
        .await
        .map_err(|error| SttError::bad_gateway(format!("read response: {error}")))?;
    let raw = &raw[..raw.len().min(MAX_RESPONSE)];
    if status != 200 {
        let text = String::from_utf8_lossy(&raw[..raw.len().min(500)]);
        let retryable = lock_on_failure(state, connection, model, status, &text, raw);
        let error = SttError::bad_gateway(format!(
            "gemini stt failed with status {status}: {}",
            String::from_utf8_lossy(&raw[..raw.len().min(300)])
        ));
        return Err(if retryable { error } else { error.stopping() });
    }
    let parsed: Value = serde_json::from_slice(raw).map_err(|error| {
        SttError::bad_gateway(format!("unmarshal gemini stt response: {error}"))
    })?;
    finish_success(state, connection, model);
    Ok(transcript_response(
        &first_candidate_text(&parsed),
        form.field("response_format"),
    ))
}

// ---------------------------------------------------------------- Live lane

/// The transcript plus the raw per-frame deltas, so verbose_json segments can be
/// shaped without fabricating timestamps the frames never carry.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct LiveResult {
    pub text: String,
    pub chunks: Vec<String>,
}

fn live_error(status: StatusCode, message: impl Into<String>) -> SttError {
    SttError::new(status.as_u16(), message)
}

/// Turns a REST base into Google's documented Live WebSocket endpoint.
pub(super) fn to_live_ws_url(base: &str, token: &str) -> Result<String, SttError> {
    let mut url = url::Url::parse(base).map_err(|_| {
        live_error(
            StatusCode::BAD_GATEWAY,
            format!("Gemini Live base URL is unparseable: {base}"),
        )
    })?;
    let scheme = match url.scheme() {
        "http" | "ws" => "ws",
        "https" | "wss" => "wss",
        _ => {
            return Err(live_error(
                StatusCode::BAD_GATEWAY,
                format!("Gemini Live needs an http(s) base URL, got \"{base}\""),
            ));
        }
    };
    let _ = url.set_scheme(scheme);
    url.set_path("/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent");
    url.set_query(None);
    url.query_pairs_mut().append_pair("key", token);
    Ok(url.into())
}

/// The text the recogniser is primed with: `system_instruction` replaces the
/// built-in directive wholesale; `prompt` and `language` only shape the default.
pub(super) fn live_system_instruction(form: &BTreeMap<String, String>) -> String {
    let get = |key: &str| form.get(key).map_or("", |value| value.trim());
    if !get("system_instruction").is_empty() {
        return get("system_instruction").to_owned();
    }
    let instruction = if get("prompt").is_empty() {
        "Transcribe the spoken audio verbatim."
    } else {
        get("prompt")
    };
    if get("language").is_empty() {
        instruction.to_owned()
    } else {
        format!("{instruction} Language: {}.", get("language"))
    }
}

pub(super) fn live_timeout(
    form: &BTreeMap<String, String>,
    key: &str,
    fallback: Duration,
) -> Duration {
    match form.get(key).and_then(|raw| raw.trim().parse::<i64>().ok()) {
        Some(ms) if ms > 0 => Duration::from_millis(ms as u64).min(MAX_TIMEOUT),
        _ => fallback,
    }
}

fn transcription_only(model: &str) -> bool {
    model.starts_with("gemini-3.5-transcribe-live")
}

fn transcription_delta(frame: &Value) -> &str {
    let delta = frame
        .pointer("/serverContent/inputTranscription/text")
        .and_then(Value::as_str)
        .unwrap_or_default();
    // A padding-only frame carries no transcript.
    if delta.trim().is_empty() { "" } else { delta }
}

/// Streams one audio file through the Live bidirectional socket and returns the
/// accumulated transcript. Containers are decoded to 16 kHz PCM16 up front; raw
/// 16 kHz PCM uploads skip ffmpeg.
pub(super) async fn transcribe_live_socket(
    base_url: &str,
    model: &str,
    token: &str,
    audio: &[u8],
    mime: &str,
    form: &BTreeMap<String, String>,
) -> Result<LiveResult, SttError> {
    if audio.is_empty() {
        return Err(live_error(StatusCode::BAD_REQUEST, "Empty audio file"));
    }
    let raw_pcm = mime.to_ascii_lowercase().replace(' ', "") == PCM_MIME;
    let pcm = if raw_pcm {
        if !audio.len().is_multiple_of(2) || audio.len() > MAX_AUDIO_SECONDS * SAMPLE_RATE * 2 {
            return Err(live_error(
                StatusCode::BAD_REQUEST,
                "Invalid PCM audio length",
            ));
        }
        audio.to_vec()
    } else {
        decode_pcm_audio(audio, SAMPLE_RATE).await?
    };
    let url = to_live_ws_url(base_url, token)?;
    // A websocket cannot be tunnelled through the proxy here, and it must not leave direct.
    if busbar_executor::egress::outbound_proxy_claims(&url) {
        return Err(live_error(
            StatusCode::BAD_GATEWAY,
            "Gemini Live cannot use the outbound proxy; refusing to connect direct",
        ));
    }
    let (mut socket, _) = tokio_tungstenite::connect_async(url).await.map_err(|_| {
        live_error(
            StatusCode::BAD_GATEWAY,
            "Gemini Live websocket connection failed",
        )
    })?;
    let mut setup = json!({
        "model": format!("models/{model}"),
        "generationConfig": {
            "responseModalities": [if transcription_only(model) { "TEXT" } else { "AUDIO" }],
            "inputAudioTranscription": {},
        },
    });
    if !transcription_only(model) {
        setup["systemInstruction"] = json!({"parts": [{"text": live_system_instruction(form)}]});
    }
    let send = |value: Value| Message::Text(value.to_string().into());
    socket
        .send(send(json!({"setup": setup})))
        .await
        .map_err(|_| {
            live_error(
                StatusCode::BAD_GATEWAY,
                "Gemini Live socket closed while sending setup",
            )
        })?;
    let mut result = LiveResult::default();
    let mut setup_done = false;
    loop {
        let wait = if setup_done {
            live_timeout(form, "turn_timeout_ms", TURN_TIMEOUT)
        } else {
            live_timeout(form, "setup_timeout_ms", SETUP_TIMEOUT)
        };
        let closed = || {
            live_error(
                StatusCode::BAD_GATEWAY,
                "Gemini Live socket closed before completion",
            )
        };
        let message = match tokio::time::timeout(wait, socket.next()).await {
            Err(_) | Ok(None | Some(Err(_))) => return Err(closed()),
            Ok(Some(Ok(message))) => message,
        };
        let data = match message {
            Message::Text(text) => text.as_str().as_bytes().to_vec(),
            Message::Binary(bytes) => bytes.to_vec(),
            Message::Close(frame) => {
                // A partial transcript beats a hard error on a graceful close;
                // silence is a hard error.
                let graceful = frame.is_some_and(|frame| frame.code == CloseCode::Normal);
                if graceful && !result.text.trim().is_empty() {
                    return Ok(result);
                }
                return Err(closed());
            }
            _ => continue,
        };
        let Ok(frame) = serde_json::from_slice::<Value>(&data) else {
            continue; // non-JSON frames carry no Live API semantics
        };
        if let Some(error) = frame.get("error").filter(|error| !error.is_null()) {
            let status = error
                .get("status")
                .filter(|status| !status.is_null())
                .map(|status| {
                    format!(
                        " ({})",
                        status
                            .as_str()
                            .map_or_else(|| status.to_string(), str::to_owned)
                    )
                })
                .unwrap_or_default();
            let message = error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or_default();
            return Err(live_error(
                StatusCode::BAD_GATEWAY,
                format!("Gemini Live error{status}: {message}"),
            ));
        }
        if frame.get("setupComplete").is_some_and(|ack| !ack.is_null()) && !setup_done {
            setup_done = true;
            for chunk in pcm.chunks(CHUNK_BYTES) {
                let audio = json!({"realtimeInput": {"audio": {
                    "mimeType": PCM_MIME,
                    "data": base64::engine::general_purpose::STANDARD.encode(chunk),
                }}});
                socket.send(send(audio)).await.map_err(|_| {
                    live_error(
                        StatusCode::BAD_GATEWAY,
                        "Gemini Live socket closed while streaming audio",
                    )
                })?;
            }
            socket
                .send(send(json!({"realtimeInput": {"audioStreamEnd": true}})))
                .await
                .map_err(|_| {
                    live_error(
                        StatusCode::BAD_GATEWAY,
                        "Gemini Live socket closed before audio ended",
                    )
                })?;
            continue;
        }
        // Server content is only meaningful after the setup ack.
        let Some(content) = frame.get("serverContent").filter(|_| setup_done) else {
            continue;
        };
        let delta = transcription_delta(&frame);
        if !delta.is_empty() {
            result.text.push_str(delta);
            result.chunks.push(delta.to_owned());
        }
        if content.get("turnComplete").and_then(Value::as_bool) == Some(true) {
            return Ok(result);
        }
    }
}

/// `{text}` by default; for verbose_json a segments list built from the
/// incremental deltas (`{id,text}` only: the frames carry no timestamps).
pub(super) fn live_response(result: &LiveResult, response_format: &str) -> Response {
    let mut payload = json!({"text": result.text});
    if response_format.trim().eq_ignore_ascii_case("verbose_json") {
        payload["segments"] = result
            .chunks
            .iter()
            .enumerate()
            .map(|(id, text)| json!({"id": id, "text": text}))
            .collect();
    }
    axum::response::IntoResponse::into_response((
        StatusCode::OK,
        [(axum::http::header::CONTENT_TYPE, "application/json")],
        payload.to_string(),
    ))
}

pub(super) async fn transcribe_live(
    state: &ApiState,
    body: &[u8],
    content_type: &str,
    target_model: &str,
    pinned: Option<&str>,
    rest_base: &str,
) -> Result<Response, SttError> {
    let form = parse_form(body, content_type).await?;
    if form.audio.is_empty() {
        return Err(live_error(
            StatusCode::BAD_REQUEST,
            "missing required field: file",
        ));
    }
    let model = if form.model.is_empty() {
        target_model.to_owned()
    } else {
        strip_gemini_provider_prefix(&form.model).to_owned()
    };
    let mime = if form.audio_type.is_empty() {
        "audio/wav"
    } else {
        &form.audio_type
    };
    let connections = rotation(state, "gemini", "stt", pinned, &model)?;
    if connections.is_empty() {
        return Err(SttError::bad_gateway("no active connection for gemini"));
    }
    let mut last = None;
    for connection in &connections {
        let data: Value = serde_json::from_str(&connection.data).unwrap_or(Value::Null);
        let key = credential(&data);
        if key.is_empty() {
            return Err(SttError::bad_gateway(format!(
                "no API key found for gemini connection {}",
                connection.id
            )));
        }
        match transcribe_live_socket(rest_base, &model, key, &form.audio, mime, &form.fields).await
        {
            Ok(result) => {
                return Ok(live_response(&result, form.field("response_format")));
            }
            Err(error) => {
                tracing::warn!(provider = "gemini", model = %model, error = %error, "gemini live stt failed");
                last = Some(error);
                if pinned.is_some() {
                    break;
                }
            }
        }
    }
    Err(last.unwrap_or_else(|| SttError::bad_gateway("no active connection for gemini")))
}

#[cfg(test)]
#[path = "stt_gemini_test.rs"]
mod stt_gemini_test;
