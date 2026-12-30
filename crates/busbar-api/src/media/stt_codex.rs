//! Codex OAuth transcription: the ChatGPT transcription endpoint addressed with
//! the Codex account's own identity. The endpoint is fixed (a connection URL
//! override is never honoured) and the answer is limited to `{text}` / plain text.

use std::{
    collections::BTreeMap,
    future::Future,
    pin::Pin,
    sync::{LazyLock, atomic::AtomicUsize},
    time::Duration,
};

use axum::{
    body::Body,
    extract::{FromRequest, Multipart, Request},
    http::{StatusCode, header},
    response::Response,
};
use busbar_db::repo::ProviderConnection;
use regex::Regex;
use serde_json::Value;

use super::stt::{
    self, MAX_AUDIO_BYTES, SttError, build_wav, credential, decode_pcm_audio, lock_on_failure,
    rotation, transcript_response,
};
use crate::ApiState;

const UPSTREAM: &str = "https://chatgpt.com/backend-api/transcribe";
const MAX_RESPONSE: usize = 1024 * 1024;
const MAX_TEXT: usize = 250_000;
const TIMEOUT: Duration = Duration::from_secs(60);
const CONCURRENCY: usize = 2;
pub(super) const FAILED: &str = "Codex transcription failed";
pub(super) const INVALID_RESPONSE: &str = "Invalid transcription response";
const SAMPLE_RATE: usize = 24_000;
const FIELDS: [&str; 6] = [
    "model",
    "file",
    "response_format",
    "language",
    "prompt",
    "temperature",
];
const UNSUPPORTED: [&str; 3] = ["language", "prompt", "temperature"];

static IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);
static TOKEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[\x21-\x7e]+$").expect("regex"));
static ACCOUNT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[\x21-\x7e]{1,256}$").expect("regex"));

pub(super) type Convert = fn(Vec<u8>) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, SttError>> + Send>>;

/// The seams production never changes: the fixed endpoint and the ffmpeg
/// conversion; tests aim them at a fake upstream and a canned WAV.
pub(super) struct Env {
    pub upstream: String,
    pub convert: Convert,
}

impl Env {
    pub(super) fn production() -> Self {
        Self {
            upstream: UPSTREAM.into(),
            convert: |audio| Box::pin(async move { convert_audio(&audio).await }),
        }
    }
}

/// Decodes to mono 24 kHz PCM16 and wraps it in a WAV container.
pub(super) async fn convert_audio(audio: &[u8]) -> Result<Vec<u8>, SttError> {
    Ok(build_wav(&decode_pcm_audio(audio, SAMPLE_RATE).await?))
}

fn failure(status: u16, message: &str) -> SttError {
    SttError::new(status, message)
}

/// The validated subset of the caller's multipart body.
#[derive(Debug, Default)]
pub(super) struct CodexForm {
    pub response_format: String,
    pub extras: BTreeMap<String, String>,
    pub file: Vec<u8>,
}

/// Reads the body once. A second `file` part would otherwise silently win and a
/// typo'd parameter would silently vanish, so duplicates and unknown fields are refused.
pub(super) async fn parse_form(body: &[u8], content_type: &str) -> Result<CodexForm, SttError> {
    if !content_type
        .to_ascii_lowercase()
        .starts_with("multipart/form-data")
    {
        return Err(failure(400, "expected multipart/form-data"));
    }
    let malformed = || failure(400, "malformed multipart body");
    let request = Request::builder()
        .header(header::CONTENT_TYPE, content_type)
        .body(Body::from(body.to_vec()))
        .map_err(|_| malformed())?;
    let mut multipart = Multipart::from_request(request, &())
        .await
        .map_err(|_| failure(400, "expected multipart/form-data"))?;
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    let mut form = CodexForm {
        response_format: "json".into(),
        ..CodexForm::default()
    };
    while let Some(field) = multipart.next_field().await.map_err(|_| malformed())? {
        let name = field.name().unwrap_or_default().to_owned();
        let count = seen.entry(name.clone()).or_default();
        *count += 1;
        if !FIELDS.contains(&name.as_str()) || *count > 1 {
            return Err(failure(400, "Unsupported or duplicate form field"));
        }
        let value = field.bytes().await.map_err(|_| malformed())?;
        match name.as_str() {
            "file" => form.file = value.to_vec(),
            "response_format" => {
                form.response_format = String::from_utf8_lossy(&value).trim().to_owned();
            }
            _ => {
                let limit = value.len().min(1 << 20);
                form.extras.insert(
                    name,
                    String::from_utf8_lossy(&value[..limit]).trim().to_owned(),
                );
            }
        }
    }
    Ok(form)
}

/// Only json/text out, no language/prompt/temperature, one non-empty file within the cap.
pub(super) fn validate_form(form: &CodexForm) -> Result<(), SttError> {
    if !matches!(form.response_format.as_str(), "json" | "text") {
        return Err(failure(
            400,
            "Only json and text response formats are supported",
        ));
    }
    for key in UNSUPPORTED {
        if form.extras.get(key).is_some_and(|value| !value.is_empty()) {
            return Err(failure(
                400,
                &format!("{key} is not supported by Codex transcription"),
            ));
        }
    }
    if form.file.is_empty() {
        return Err(failure(400, "A non-empty audio file is required"));
    }
    if form.file.len() > MAX_AUDIO_BYTES {
        return Err(failure(413, "Audio exceeds 25 MiB"));
    }
    Ok(())
}

/// Bounds and validates the upstream answer: a JSON object whose `text` is a
/// string within the length cap.
pub(super) fn read_response(raw: &[u8]) -> Result<String, SttError> {
    if raw.len() > MAX_RESPONSE {
        return Err(failure(502, "Body exceeds size limit"));
    }
    serde_json::from_slice::<Value>(raw)
        .ok()
        .and_then(|value| value.get("text").and_then(Value::as_str).map(str::to_owned))
        .filter(|text| text.len() <= MAX_TEXT)
        .ok_or_else(|| failure(502, INVALID_RESPONSE))
}

struct Slot;
impl Slot {
    fn acquire() -> Option<Self> {
        use std::sync::atomic::Ordering::SeqCst;
        IN_FLIGHT
            .try_update(SeqCst, SeqCst, |current| {
                (current < CONCURRENCY).then_some(current + 1)
            })
            .ok()
            .map(|_| Slot)
    }
}
impl Drop for Slot {
    fn drop(&mut self) {
        IN_FLIGHT.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

fn account_id(data: &Value) -> String {
    ["workspaceId", "chatgptAccountId", "accountId"]
        .iter()
        .find_map(|key| {
            data.pointer(&format!("/providerSpecificData/{key}"))
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
        })
        .unwrap_or_default()
        .to_owned()
}

fn multipart_wav(wav: &[u8]) -> (String, Vec<u8>) {
    let boundary = "----busbar-codex-stt";
    let mut body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.wav\"\r\nContent-Type: audio/wav\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(wav);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

async fn post_transcribe(
    client: &busbar_chat::egress_client::EgressClient,
    env: &Env,
    token: &str,
    account: &str,
    wav: &[u8],
) -> Result<reqwest::Response, SttError> {
    let (content_type, body) = multipart_wav(wav);
    client
        .post(&env.upstream)
        .timeout(TIMEOUT)
        .header("Authorization", format!("Bearer {token}"))
        .header("ChatGPT-Account-Id", account)
        .header(
            "User-Agent",
            busbar_chat::lanes::codex_version::identity_headers().0,
        )
        .header("Content-Type", content_type)
        .body(body)
        .send()
        .await
        .map_err(|_| failure(502, FAILED))
}

/// Transcribes over a Codex OAuth connection, falling back across accounts.
pub(super) async fn transcribe(
    state: &ApiState,
    body: &[u8],
    content_type: &str,
    pinned: Option<&str>,
    env: &Env,
) -> Result<Response, SttError> {
    let connections = rotation(state, "codex", "stt", pinned, stt::CODEX_MODEL)?;
    if connections.is_empty() {
        return Err(SttError::bad_gateway("no active connection for codex"));
    }
    let mut last = SttError::bad_gateway("no active connection for codex");
    for connection in &connections {
        match try_connection(state, body, content_type, connection, env).await {
            Ok(response) => return Ok(response),
            Err(error) => {
                // Bad audio and unsupported parameters are client errors, not
                // broken accounts: they end the request.
                let client_error = matches!(error.status.as_u16(), 400 | 413 | 504);
                last = error;
                if pinned.is_some() || client_error {
                    return Err(last);
                }
            }
        }
    }
    Err(last)
}

async fn try_connection(
    state: &ApiState,
    body: &[u8],
    content_type: &str,
    connection: &ProviderConnection,
    env: &Env,
) -> Result<Response, SttError> {
    let mut data = super::forward_conn::refreshed_data(state, connection, false).await;
    let mut token = credential(&data).to_owned();
    if token.is_empty() {
        return Err(SttError::bad_gateway(format!(
            "no API key found for codex connection {}",
            connection.id
        )));
    }
    let form = parse_form(body, content_type).await?;
    validate_form(&form)?;
    let account = account_id(&data);
    if !TOKEN.is_match(&token) || !ACCOUNT.is_match(&account) {
        return Err(failure(401, "A valid Codex OAuth account is required"));
    }
    let Some(_slot) = Slot::acquire() else {
        return Err(failure(503, "Transcription capacity reached"));
    };
    let wav = (env.convert)(form.file.clone()).await?;
    crate::media::meter::note_connection(connection);
    let client = super::forward_conn::connection_client(state, &connection.provider, &data, false, "")
        .map_err(SttError::bad_gateway)?;
    let mut response = post_transcribe(&client, env, &token, &account, &wav).await?;
    if response.status() == StatusCode::UNAUTHORIZED {
        // One forced refresh and one retry: a token the lazy check considered
        // valid can still have been revoked upstream.
        data = super::forward_conn::refreshed_data(state, connection, true).await;
        let forced = credential(&data).to_owned();
        if !forced.is_empty() && forced != token {
            token = forced;
            response = post_transcribe(&client, env, &token, &account, &wav).await?;
        }
    }
    let status = response.status().as_u16();
    if !(200..=299).contains(&status) {
        let raw = response.bytes().await.unwrap_or_default();
        let head = &raw[..raw.len().min(4096)];
        lock_on_failure(
            state,
            connection,
            stt::CODEX_MODEL,
            status,
            &String::from_utf8_lossy(head),
            head,
        );
        let status = if (400..=599).contains(&status) {
            status
        } else {
            502
        };
        return Err(failure(status, FAILED));
    }
    let raw = response.bytes().await.map_err(|_| failure(502, FAILED))?;
    let text = read_response(&raw[..raw.len().min(MAX_RESPONSE + 1)])?;
    let _ = state.repo.update_connection_last_used(&connection.id);
    Ok(transcript_response(&text, &form.response_format))
}

#[cfg(test)]
#[path = "stt_codex_test.rs"]
mod stt_codex_test;
