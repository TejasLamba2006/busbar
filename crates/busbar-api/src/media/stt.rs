//! Speech-to-text lanes that do not speak the OpenAI multipart contract:
//! Codex OAuth, Claude OAuth, Antigravity, Gemini whole-file REST and Gemini Live.
//! `dispatch` claims a transcription request only for those providers.

use std::{collections::BTreeMap, path::Path, time::Duration};

use axum::{
    body::Body,
    extract::{FromRequest, Multipart, Request},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use busbar_db::repo::ProviderConnection;
use serde_json::Value;

use super::error_json::json_error;
use crate::ApiState;

pub(super) const CODEX_MODEL: &str = "transcribe";
pub(super) const CODEX_MODEL_HINT: &str = "Use model cx/transcribe for Codex STT";
pub(super) const MAX_AUDIO_BYTES: usize = 25 * 1024 * 1024;
pub(super) const MAX_AUDIO_SECONDS: usize = 120;
const DECODE_TIMEOUT: Duration = Duration::from_secs(15);
pub(super) const ANTIGRAVITY_USER_AGENT: &str = "antigravity/cli/1.5.9 (aidev_client; os_type=windows; arch=amd64; cl=1021519450; auth_method=consumer)";
pub(super) const ANTIGRAVITY_VERSION: &str = "1.5.9";
pub(super) const TRANSCRIBE_INSTRUCTION: &str = "Generate an accurate transcript of the speech in this audio. Return only the transcribed text, with no preamble, markdown code blocks, or commentary.";

/// A failure with the HTTP status the caller must answer with. `stop` ends the
/// account rotation (an upstream refusal every account would meet identically).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SttError {
    pub status: StatusCode,
    pub message: String,
    pub stop: bool,
}

impl SttError {
    pub(super) fn new(status: u16, message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
            message: message.into(),
            stop: false,
        }
    }
    pub(super) fn bad_gateway(message: impl Into<String>) -> Self {
        Self::new(502, message)
    }
    pub(super) fn stopping(mut self) -> Self {
        self.stop = true;
        self
    }
    pub(super) fn into_response(self) -> Response {
        json_error(self.status, self.message)
    }
}

impl std::fmt::Display for SttError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// The multipart fields every STT lane reads.
#[derive(Debug, Default)]
pub(super) struct Form {
    pub audio: Vec<u8>,
    pub audio_type: String,
    pub filename: String,
    pub model: String,
    /// Every other field, trimmed.
    pub fields: BTreeMap<String, String>,
}

impl Form {
    pub(super) fn field(&self, name: &str) -> &str {
        self.fields.get(name).map_or("", String::as_str)
    }
}

pub(super) async fn parse_form(body: &[u8], content_type: &str) -> Result<Form, SttError> {
    const INVALID: &str = "invalid multipart form data";
    let request = Request::builder()
        .header(header::CONTENT_TYPE, content_type)
        .body(Body::from(body.to_vec()))
        .map_err(|_| SttError::bad_gateway(INVALID))?;
    let mut multipart = Multipart::from_request(request, &())
        .await
        .map_err(|_| SttError::bad_gateway(INVALID))?;
    let mut form = Form::default();
    let mut seen_model = false;
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|_| SttError::bad_gateway(INVALID))?
    {
        let name = field.name().unwrap_or_default().to_owned();
        let file_name = field.file_name().map(str::to_owned);
        let part_type = field.content_type().map(str::to_owned);
        let value = field
            .bytes()
            .await
            .map_err(|_| SttError::bad_gateway(INVALID))?;
        match name.as_str() {
            "file" => {
                form.audio = value.to_vec();
                form.audio_type = part_type.unwrap_or_default();
                form.filename = file_name.unwrap_or_default();
            }
            "model" if seen_model => {
                return Err(SttError::new(400, "the model field may be sent once"));
            }
            "model" => {
                seen_model = true;
                form.model = String::from_utf8_lossy(&value).trim().to_owned();
            }
            _ => {
                form.fields
                    .insert(name, String::from_utf8_lossy(&value).trim().to_owned());
            }
        }
    }
    Ok(form)
}

/// The words of a comma separated `keyterms` field.
pub(super) fn key_terms(field: &str) -> impl Iterator<Item = &str> {
    field.split(',').map(str::trim).filter(|term| !term.is_empty())
}

pub(super) fn detect_audio_mime(filename: &str) -> &'static str {
    match Path::new(filename)
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("wav") => "audio/wav",
        Some("m4a") => "audio/mp4",
        Some("ogg" | "opus") => "audio/ogg",
        Some("flac") => "audio/flac",
        Some("webm") => "audio/webm",
        _ => "audio/mpeg",
    }
}

/// Wraps mono 24 kHz PCM16 samples in the canonical 44-byte WAV header.
pub(super) fn build_wav(pcm: &[u8]) -> Vec<u8> {
    const SAMPLE_RATE: u32 = 24_000;
    let mut wav = Vec::with_capacity(44 + pcm.len());
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&((36 + pcm.len()) as u32).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    wav.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
    wav.extend_from_slice(pcm);
    wav
}

/// Decodes an uploaded container to mono PCM16 at `sample_rate` with ffmpeg.
/// The input is staged in a private temp dir removed on every path; a
/// recording longer than [`MAX_AUDIO_SECONDS`] is refused rather than truncated.
pub(super) async fn decode_pcm_audio(
    audio: &[u8],
    sample_rate: usize,
) -> Result<Vec<u8>, SttError> {
    if audio.len() > MAX_AUDIO_BYTES {
        return Err(SttError::new(413, "Audio exceeds size limit"));
    }
    let max_pcm = MAX_AUDIO_SECONDS * sample_rate * 2;
    let failed = || SttError::new(502, "Audio conversion failed");
    let dir = tempfile::Builder::new()
        .prefix("busbar-stt-")
        .tempdir()
        .map_err(|_| failed())?;
    let input = dir.path().join("input");
    std::fs::write(&input, audio).map_err(|_| failed())?;
    let command = tokio::process::Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-threads",
            "1",
            "-protocol_whitelist",
            "file,pipe",
            "-format_whitelist",
            "wav,mp3,mov,matroska,webm,ogg,flac,aac",
            "-i",
        ])
        .arg(&input)
        .args(["-map", "0:a:0", "-vn", "-t"])
        .arg(format!("{:.2}", MAX_AUDIO_SECONDS as f64 + 0.01))
        .args(["-threads", "1", "-ac", "1", "-ar"])
        .arg(sample_rate.to_string())
        .args(["-c:a", "pcm_s16le", "-f", "s16le", "pipe:1"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    let output = match tokio::time::timeout(DECODE_TIMEOUT, command).await {
        Err(_) => return Err(SttError::new(504, "Audio conversion timed out")),
        Ok(Err(error)) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(SttError::new(503, "ffmpeg is required for transcription"));
        }
        Ok(Err(_)) => return Err(failed()),
        Ok(Ok(output)) => output,
    };
    let invalid = || SttError::new(400, "Invalid or unsupported audio");
    if !output.status.success() || output.stdout.is_empty() {
        return Err(invalid());
    }
    if output.stdout.len() > max_pcm {
        return Err(SttError::new(
            400,
            format!("Audio duration exceeds {MAX_AUDIO_SECONDS} seconds"),
        ));
    }
    Ok(output.stdout)
}

/// Active connections of `provider` usable for `kind`, in rotation order,
/// honouring a pinned connection id and skipping model-locked accounts.
pub(super) fn rotation(
    state: &ApiState,
    provider: &str,
    kind: &str,
    pinned: Option<&str>,
    lock_model: &str,
) -> Result<Vec<ProviderConnection>, SttError> {
    let connections = crate::media::forward::media_connections(state, provider, kind, lock_model)
        .map_err(|message| SttError::new(404, message))?;
    Ok(connections
        .into_iter()
        .filter(|connection| pinned.is_none_or(|id| id == connection.id))
        .filter(|connection| {
            !state
                .repo
                .is_connection_model_locked(&connection.id, lock_model)
                .unwrap_or(false)
        })
        .collect())
}

pub(super) fn pinned_id<'a>(headers: &'a HeaderMap, target_connection: &'a str) -> Option<&'a str> {
    headers
        .get("x-connection-id")
        .or_else(|| headers.get("x-provider-connection-id"))
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty())
        .or((!target_connection.is_empty()).then_some(target_connection))
}

pub(super) fn credential(data: &Value) -> &str {
    data.get("apiKey")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .or_else(|| data.get("accessToken").and_then(Value::as_str))
        .unwrap_or_default()
}

/// Cools the account down when the upstream failure is fallback-eligible and
/// reports whether the classifier asked to fall back.
pub(super) fn lock_on_failure(
    state: &ApiState,
    connection: &ProviderConnection,
    model: &str,
    status: u16,
    message: &str,
    raw: &[u8],
) -> bool {
    // Go's codex and antigravity media handlers classify with `ClassifyError`: no provider rules.
    let classification = if matches!(connection.provider.as_str(), "codex" | "antigravity") {
        busbar_providers::errors::classify_error(status, message, 0, Some(raw))
    } else {
        busbar_providers::errors::classify_error_for_provider(
            status,
            message,
            0,
            &connection.provider,
            Some(raw),
        )
    };
    if classification.should_fallback && !super::is_probe() {
        let _ = state.repo.lock_connection_model(
            &connection.id,
            model,
            (classification.cooldown_ms / 1000).max(1) as i64,
            classification.new_backoff_level as i64,
        );
    }
    classification.should_fallback
}

/// A served request stamps lastUsed and, unless it is a probe, clears the
/// account state it proves healthy: the model lock, the account cooldown and
/// the ban-failure streak.
pub(super) fn finish_success(state: &ApiState, connection: &ProviderConnection, model: &str) {
    let _ = state.repo.update_connection_last_used(&connection.id);
    if super::is_probe() {
        return;
    }
    let _ = state.repo.unlock_connection_model(&connection.id, model);
    let _ = state.repo.clear_connection_rate_limit(&connection.id);
    let _ = state.repo.clear_connection_account_ban_lock(&connection.id);
}

/// `{text}` JSON, or plain text for `response_format=text`.
pub(super) fn transcript_response(transcript: &str, response_format: &str) -> Response {
    if response_format == "text" {
        (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            transcript.to_owned(),
        )
            .into_response()
    } else {
        (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/json")],
            serde_json::json!({"text": transcript}).to_string(),
        )
            .into_response()
    }
}

/// First text part of the first candidate, trimmed.
pub(super) fn first_candidate_text(response: &Value) -> String {
    response
        .pointer("/candidates/0/content/parts/0/text")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned()
}

/// Claims a transcription request for the lanes in this module.
pub(super) async fn dispatch(
    state: &ApiState,
    model: &str,
    body: &[u8],
    headers: &HeaderMap,
    path: &str,
) -> Option<Response> {
    if !path.ends_with("transcriptions") {
        return None;
    }
    let content_type = headers.get(header::CONTENT_TYPE)?.to_str().ok()?;
    if !content_type
        .to_ascii_lowercase()
        .starts_with("multipart/form-data")
    {
        return None;
    }
    let requested = if model.is_empty() { "whisper-1" } else { model };
    let target = busbar_chat::resolution::resolve_model(&state.chat, requested).ok()?;
    let provider = busbar_providers::models::resolve_provider_alias(&target.provider);
    let pinned = pinned_id(headers, &target.connection_id);
    let outcome = match provider {
        "antigravity" => {
            super::stt_antigravity::transcribe(state, body, content_type, &target.model, pinned)
                .await
        }
        "codex" => {
            if target.model != CODEX_MODEL {
                return Some(json_error(StatusCode::BAD_REQUEST, CODEX_MODEL_HINT));
            }
            super::stt_codex::transcribe(
                state,
                body,
                content_type,
                pinned,
                &super::stt_codex::Env::production(),
            )
            .await
        }
        "claude" => {
            if target.model != super::stt_claude::MODEL {
                return Some(json_error(StatusCode::BAD_REQUEST, super::stt_claude::MODEL_HINT));
            }
            super::stt_claude::transcribe(
                state,
                body,
                content_type,
                pinned,
                &super::stt_claude::Env::production(),
            )
            .await
        }
        "soniox" | "smallest" | "sarvam" => {
            super::speech_vendors::transcribe(state, provider, body, content_type, &target.model, pinned).await
        }
        "gemini" => {
            let custom_live = || {
                state.repo.get_custom_models().unwrap_or_default().iter().any(|row| {
                    row.model_type == "stt"
                        && row.id == target.model
                        && busbar_providers::registry::resolve_alias(&row.provider_alias) == provider
                        && row.transport.trim() == "gemini-live"
                })
            };
            if super::stt_gemini::is_live_model(&target.model) || custom_live() {
                super::stt_gemini::transcribe_live(
                    state,
                    body,
                    content_type,
                    &target.model,
                    pinned,
                    super::stt_gemini::LIVE_REST_BASE,
                )
                .await
            } else {
                super::stt_gemini::transcribe_rest(state, body, content_type, &target.model, pinned)
                    .await
            }
        }
        _ => return None,
    };
    Some(outcome.unwrap_or_else(SttError::into_response))
}
