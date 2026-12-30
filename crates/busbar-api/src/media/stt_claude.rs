//! Claude Code voice dictation (`cc/transcribe`): 16 kHz PCM16 over Anthropic's `voice_stream`
//! WebSocket with the Claude account's own OAuth token. The endpoint is fixed; a connection URL
//! override is never honoured, because it would receive that token.

use std::{collections::HashSet, time::Duration};

use axum::{
    Json,
    response::{IntoResponse, Response},
};
use busbar_db::repo::ProviderConnection;
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::{sync::Semaphore, time::Instant};
use tokio_tungstenite::tungstenite::{
    self, Message,
    client::IntoClientRequest,
    http::{HeaderMap, HeaderValue},
    protocol::frame::coding::CloseCode,
};

use super::stt::{MAX_AUDIO_BYTES, SttError, decode_pcm_audio, lock_on_failure, rotation, transcript_response};
use super::stt_codex::{Convert, parse_form};
use crate::ApiState;

pub(super) const MODEL: &str = "transcribe";
pub(super) const MODEL_HINT: &str = "Use model cc/transcribe for Claude STT";
const UPSTREAM: &str = "wss://api.anthropic.com/api/ws/speech_to_text/voice_stream";
const SAMPLE_RATE: usize = 16_000;
/// One second of audio.
const CHUNK_BYTES: usize = 32_000;
const KEYTERMS_MAX: usize = 1024;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const TOTAL_TIMEOUT: Duration = Duration::from_secs(60);
/// How long the transcript may stay silent once all audio is sent: before the first word, after a
/// word, and after the end of an utterance.
const FIRST_WORD: Duration = Duration::from_secs(30);
const NEXT_WORD: Duration = Duration::from_secs(2);
const AFTER_UTTERANCE: Duration = Duration::from_millis(250);

static SLOTS: Semaphore = Semaphore::const_new(4);

const LANGUAGES: [&str; 20] = [
    "en", "es", "fr", "ja", "de", "pt", "it", "ko", "hi", "id", "ru", "pl", "tr", "nl", "uk", "el", "cs", "da", "sv",
    "no",
];
const LANGUAGE_NAMES: &[(&str, &str)] = &[
    ("english", "en"),
    ("spanish", "es"),
    ("español", "es"),
    ("espanol", "es"),
    ("french", "fr"),
    ("français", "fr"),
    ("francais", "fr"),
    ("japanese", "ja"),
    ("日本語", "ja"),
    ("german", "de"),
    ("deutsch", "de"),
    ("portuguese", "pt"),
    ("português", "pt"),
    ("portugues", "pt"),
    ("italian", "it"),
    ("italiano", "it"),
    ("korean", "ko"),
    ("한국어", "ko"),
    ("hindi", "hi"),
    ("हिन्दी", "hi"),
    ("हिंदी", "hi"),
    ("indonesian", "id"),
    ("bahasa indonesia", "id"),
    ("bahasa", "id"),
    ("russian", "ru"),
    ("русский", "ru"),
    ("polish", "pl"),
    ("polski", "pl"),
    ("turkish", "tr"),
    ("türkçe", "tr"),
    ("turkce", "tr"),
    ("dutch", "nl"),
    ("nederlands", "nl"),
    ("ukrainian", "uk"),
    ("українська", "uk"),
    ("greek", "el"),
    ("ελληνικά", "el"),
    ("czech", "cs"),
    ("čeština", "cs"),
    ("cestina", "cs"),
    ("danish", "da"),
    ("dansk", "da"),
    ("swedish", "sv"),
    ("svenska", "sv"),
    ("norwegian", "no"),
    ("norsk", "no"),
];

/// The endpoint and the ffmpeg conversion; only tests change them.
pub(super) struct Env {
    pub upstream: String,
    pub decode: Convert,
}

impl Env {
    pub(super) fn production() -> Self {
        Self {
            upstream: UPSTREAM.into(),
            decode: |audio| Box::pin(async move { decode_pcm_audio(&audio, SAMPLE_RATE).await }),
        }
    }
}

/// The language code the endpoint knows; English for anything else.
pub(super) fn voice_language(raw: &str) -> &'static str {
    let wanted = raw.trim().to_lowercase();
    let code = |value: &str| LANGUAGES.into_iter().find(|known| *known == value);
    code(&wanted)
        .or_else(|| LANGUAGE_NAMES.iter().find(|(name, _)| *name == wanted).map(|(_, code)| *code))
        .or_else(|| code(wanted.split(['-', '_']).next().unwrap_or_default()))
        .unwrap_or("en")
}

/// The prompt as the words Claude Code sends along: printable ASCII, each once, 1024 characters.
pub(super) fn keyterms(prompt: &str) -> String {
    let mut seen = HashSet::new();
    let mut terms = String::new();
    for part in prompt.split([',', '\r', '\n']) {
        let printable: String = part
            .chars()
            .filter(|c| c.is_ascii_graphic() || *c == ' ')
            .collect();
        let term = printable.split_whitespace().collect::<Vec<_>>().join(" ");
        if term.is_empty() || seen.contains(&term) {
            continue;
        }
        let comma = usize::from(!terms.is_empty());
        if terms.len() + comma + term.len() > KEYTERMS_MAX {
            break;
        }
        if comma == 1 {
            terms.push(',');
        }
        terms.push_str(&term);
        seen.insert(term);
    }
    terms
}

/// What was heard so far. Each text frame repeats the current utterance from its start.
#[derive(Default)]
struct Transcript {
    done: Vec<String>,
    current: String,
}

impl Transcript {
    fn end_utterance(&mut self) {
        let text = std::mem::take(&mut self.current);
        if !text.trim().is_empty() {
            self.done.push(text.trim().to_owned());
        }
    }

    /// Words that arrived count, also when the stream then broke.
    fn finish(mut self, broken: Option<SttError>) -> Result<Vec<String>, SttError> {
        self.end_utterance();
        match broken {
            Some(error) if self.done.is_empty() => Err(error),
            _ => Ok(self.done),
        }
    }
}

fn headers(token: &str, keyterms: &str) -> Option<HeaderMap> {
    let agent = format!("claude-cli/{} (external, cli)", busbar_chat::lanes::claude_version::current());
    let platform = match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        _ => "linux",
    };
    let mut headers = HeaderMap::new();
    let mut authorization = HeaderValue::from_str(&format!("Bearer {token}")).ok()?;
    authorization.set_sensitive(true);
    headers.insert("authorization", authorization);
    headers.insert("user-agent", HeaderValue::from_str(&agent).ok()?);
    headers.insert("x-app", HeaderValue::from_static("cli"));
    headers.insert("anthropic-client-platform", HeaderValue::from_static(platform));
    if !keyterms.is_empty() {
        headers.insert("x-config-keyterms", HeaderValue::from_str(keyterms).ok()?);
    }
    Some(headers)
}

/// Sends the audio and returns the utterances heard in it.
async fn stream(upstream: &str, headers: HeaderMap, language: &str, pcm: &[u8]) -> Result<Vec<String>, SttError> {
    let lost = |what: &str| SttError::bad_gateway(format!("Claude voice stream {what}"));
    let url = format!(
        "{upstream}?encoding=linear16&sample_rate={SAMPLE_RATE}&channels=1&endpointing_ms=300&utterance_end_ms=1000&language={language}&use_conversation_engine=true"
    );
    let mut request = url.into_client_request().map_err(|_| lost("address is invalid"))?;
    request.headers_mut().extend(headers);
    let connect = tokio_tungstenite::connect_async(request);
    let socket = match tokio::time::timeout(HANDSHAKE_TIMEOUT, connect).await {
        Ok(Ok((socket, _))) => socket,
        Ok(Err(tungstenite::Error::Http(answer))) => {
            let status = answer.status().as_u16();
            let answered = if (400..=599).contains(&status) { status } else { 502 };
            return Err(SttError::new(answered, format!("Claude voice stream rejected with HTTP {status}")));
        }
        Ok(Err(error)) => return Err(lost(&format!("connection error: {error}"))),
        Err(_) => return Err(lost("did not answer")),
    };
    let (mut sink, mut frames) = socket.split();
    // Sent while reading, so a server that answers early never waits for us.
    let mut send = std::pin::pin!(async {
        sink.send(Message::text(r#"{"type":"KeepAlive"}"#)).await?;
        for chunk in pcm.chunks(CHUNK_BYTES) {
            sink.send(Message::binary(chunk.to_vec())).await?;
        }
        sink.send(Message::text(r#"{"type":"CloseStream"}"#)).await
    });
    let mut heard = Transcript::default();
    let mut silence_ends: Option<Instant> = None;
    loop {
        let frame = tokio::select! {
            sent = &mut send, if silence_ends.is_none() => {
                if sent.is_err() {
                    return heard.finish(Some(lost("closed while the audio was sent")));
                }
                silence_ends = Some(Instant::now() + FIRST_WORD);
                continue;
            }
            () = tokio::time::sleep_until(silence_ends.unwrap_or_else(Instant::now)), if silence_ends.is_some() => {
                return heard.finish(None);
            }
            frame = frames.next() => frame,
        };
        let frame: Value = match frame {
            Some(Ok(Message::Text(text))) => serde_json::from_str(text.as_str()).unwrap_or_default(),
            Some(Ok(Message::Binary(bytes))) => serde_json::from_slice(&bytes).unwrap_or_default(),
            Some(Ok(Message::Close(frame))) => {
                let broken = frame.filter(|frame| frame.code != CloseCode::Normal);
                return heard.finish(broken.map(|frame| lost(&format!("closed ({}: {})", frame.code, frame.reason))));
            }
            Some(Ok(_)) => continue,
            Some(Err(error)) => return heard.finish(Some(lost(&format!("connection error: {error}")))),
            None => return heard.finish(Some(lost("ended early"))),
        };
        let text = |name: &str| frame.get(name).and_then(Value::as_str).filter(|text| !text.is_empty());
        let silence = match text("type") {
            Some("TranscriptInterim" | "TranscriptText") => {
                if let Some(words) = text("data") {
                    heard.current = words.to_owned();
                }
                NEXT_WORD
            }
            Some("TranscriptEndpoint") => {
                heard.end_utterance();
                AFTER_UTTERANCE
            }
            Some("TranscriptError" | "error") => {
                let reason = text("description").or(text("message")).or(text("error_code")).unwrap_or("failed");
                return heard.finish(Some(SttError::bad_gateway(format!("Claude voice stream: {reason}"))));
            }
            _ => continue,
        };
        if silence_ends.is_some() {
            silence_ends = Some(Instant::now() + silence);
        }
    }
}

/// Transcribes over a Claude OAuth account, falling back across accounts.
pub(super) async fn transcribe(
    state: &ApiState,
    body: &[u8],
    content_type: &str,
    pinned: Option<&str>,
    env: &Env,
) -> Result<Response, SttError> {
    let work = transcribe_in_time(state, body, content_type, pinned, env);
    tokio::time::timeout(TOTAL_TIMEOUT, work)
        .await
        .unwrap_or_else(|_| Err(SttError::new(504, "Claude transcription timed out")))
}

async fn transcribe_in_time(
    state: &ApiState,
    body: &[u8],
    content_type: &str,
    pinned: Option<&str>,
    env: &Env,
) -> Result<Response, SttError> {
    let form = parse_form(body, content_type).await?;
    let format = form.response_format.to_lowercase();
    if !matches!(format.as_str(), "" | "json" | "text" | "verbose_json") {
        return Err(SttError::new(400, "Only json, text, and verbose_json response formats are supported"));
    }
    if form.file.is_empty() {
        return Err(SttError::new(400, "A non-empty audio file is required"));
    }
    if form.file.len() > MAX_AUDIO_BYTES {
        return Err(SttError::new(413, "Audio exceeds 25 MiB"));
    }
    let connections = rotation(state, "claude", "stt", pinned, MODEL)?;
    let _slot = SLOTS
        .try_acquire()
        .map_err(|_| SttError::new(503, "Transcription capacity reached"))?;
    let extra = |name: &str| form.extras.get(name).map_or("", String::as_str);
    let (language, keyterms) = (voice_language(extra("language")), keyterms(extra("prompt")));
    let pcm = (env.decode)(form.file).await?;

    let mut last = SttError::bad_gateway("no active connection for claude");
    for connection in &connections {
        match try_connection(state, connection, env, language, &keyterms, &pcm).await {
            Ok(utterances) => {
                let _ = state.repo.update_connection_last_used(&connection.id);
                let text = utterances.join(" ");
                if format != "verbose_json" {
                    return Ok(transcript_response(&text, &format));
                }
                let segments: Vec<Value> =
                    utterances.iter().enumerate().map(|(id, text)| json!({"id": id, "text": text})).collect();
                return Ok(Json(json!({"text": text, "segments": segments})).into_response());
            }
            Err(error) => {
                let message = error.message.clone();
                lock_on_failure(state, connection, MODEL, error.status.as_u16(), &message, message.as_bytes());
                last = error;
            }
        }
    }
    Err(last)
}

async fn try_connection(
    state: &ApiState,
    connection: &ProviderConnection,
    env: &Env,
    language: &str,
    keyterms: &str,
    pcm: &[u8],
) -> Result<Vec<String>, SttError> {
    let access_token = |data: &Value| data.get("accessToken").and_then(Value::as_str).unwrap_or_default().to_owned();
    let mut data = super::forward_conn::refreshed_data(state, connection, false).await;
    // A websocket cannot be tunnelled through a proxy here, and it must not leave direct.
    let egress = busbar_chat::egress::resolve_call_egress(&state.repo, "claude", &data.to_string(), &env.upstream)
        .map_err(|refusal| SttError::bad_gateway(refusal.message()))?;
    if !matches!(egress.route, busbar_chat::egress::Route::Direct)
        || busbar_executor::egress::outbound_proxy_claims(&env.upstream)
    {
        return Err(SttError::bad_gateway(
            "Claude transcription cannot use a proxy; refusing to connect direct",
        ));
    }
    crate::media::meter::note_connection(connection);
    let mut refreshed = false;
    loop {
        let token = access_token(&data);
        let headers = Some(token.as_str())
            .filter(|token| !token.is_empty())
            .and_then(|token| headers(token, keyterms))
            .ok_or_else(|| SttError::new(401, "A valid Claude OAuth account is required"))?;
        let result = stream(&env.upstream, headers, language, pcm).await;
        // One forced refresh: a token that looks valid can have been revoked upstream.
        if !refreshed && result.as_ref().is_err_and(|error| error.status.as_u16() == 401) {
            refreshed = true;
            data = super::forward_conn::refreshed_data(state, connection, true).await;
            if access_token(&data) != token {
                continue;
            }
        }
        return result;
    }
}

#[cfg(test)]
#[path = "stt_claude_test.rs"]
mod stt_claude_test;
