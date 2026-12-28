//! Busbar commit 4d2a8484: Sarvam speech to text, ElevenLabs `output_format` passthrough and the
//! per-connection residency root. Expected requests are the ones `sttCore.js` and the ElevenLabs
//! adapter (`ttsProviders/elevenlabs.js`) build.
use std::sync::{Arc, Mutex};

use axum::{
    Router,
    body::Bytes,
    http::{HeaderMap, StatusCode, Uri},
    routing::any,
};
use serde_json::{Value, json};

use crate::media::test_support::{multipart, post, seed_connection, serve, state};

type Seen = Arc<Mutex<Vec<(String, String, HeaderMap, Vec<u8>)>>>;

async fn upstream(status: StatusCode, content_type: &'static str, body: &'static [u8]) -> (String, Seen) {
    let seen: Seen = Arc::default();
    let log = seen.clone();
    let app = Router::new().fallback(any(move |uri: Uri, headers: HeaderMap, bytes: Bytes| {
        let log = log.clone();
        async move {
            log.lock().unwrap().push((uri.path().to_owned(), uri.query().unwrap_or_default().to_owned(), headers, bytes.to_vec()));
            (status, [("content-type", content_type)], body.to_vec())
        }
    }));
    (format!("http://{}", serve(app).await), seen)
}

async fn transcribe(state: &crate::ApiState, parts: &[(&str, Option<&str>, &[u8])]) -> (StatusCode, Vec<u8>) {
    let (content_type, body) = multipart(parts);
    let (status, _, bytes) = post(crate::media::audio::routes(), state, "/v1/audio/transcriptions", &content_type, body, &[]).await;
    (status, bytes)
}

const SARVAM_REPLY: &[u8] = r#"{"request_id":"r1","transcript":"नमस्ते","language_code":"hi-IN"}"#.as_bytes();

#[tokio::test]
async fn sarvam_sends_file_model_and_language_with_the_subscription_key() {
    let (base, seen) = upstream(StatusCode::OK, "application/json", SARVAM_REPLY).await;
    let (_dir, state) = state();
    seed_connection(&state, "conn-sv", "sarvam", "apikey", 1, json!({"apiKey": "sv-TEST", "baseUrl": format!("{base}/speech-to-text")}));
    let (status, body) = transcribe(&state, &[("file", Some("a.wav"), &[1, 2, 3, 4]), ("model", None, b"sarvam/saarika:v2.5"), ("language", None, b"hi-IN")]).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert_eq!(serde_json::from_slice::<Value>(&body).unwrap(), json!({"text": "नमस्ते", "language": "hi-IN"}));
    let seen = seen.lock().unwrap();
    let (path, _, headers, form) = &seen[0];
    assert_eq!(path, "/speech-to-text");
    assert_eq!(headers["api-subscription-key"], "sv-TEST");
    assert!(headers.get("authorization").is_none(), "Sarvam takes only its own key header");
    let form = String::from_utf8_lossy(form);
    assert!(form.contains("name=\"model\"\r\n\r\nsaarika:v2.5\r\n"), "{form}");
    assert!(form.contains("name=\"language_code\"\r\n\r\nhi-IN\r\n"), "{form}");
    assert!(form.contains("name=\"file\"; filename=\"a.wav\""), "{form}");
    // The test client sends application/octet-stream, which Sarvam refuses; the file name decides.
    assert!(form.contains("Content-Type: audio/wav\r\n"), "{form}");
}

#[tokio::test]
async fn sarvam_gets_the_audio_type_the_client_sent() {
    let (base, seen) = upstream(StatusCode::OK, "application/json", SARVAM_REPLY).await;
    let (_dir, state) = state();
    seed_connection(&state, "conn-sv", "sarvam", "apikey", 1, json!({"apiKey": "sv-TEST", "baseUrl": format!("{base}/speech-to-text")}));
    // A browser recording: a name without an extension, the type in the part's header.
    let body = b"--b\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nsarvam/saarika:v2.5\r\n--b\r\nContent-Disposition: form-data; name=\"file\"; filename=\"blob\"\r\ncontent-type: audio/webm;codecs=opus\r\n\r\nabc\r\n--b--\r\n";
    let (status, _, _) = post(crate::media::audio::routes(), &state, "/v1/audio/transcriptions", "multipart/form-data; boundary=b", body.to_vec(), &[]).await;
    assert_eq!(status, StatusCode::OK);
    let form = String::from_utf8_lossy(&seen.lock().unwrap()[0].3).to_ascii_lowercase();
    assert!(form.contains("content-type: audio/webm;codecs=opus\r\n"), "{form}");
}

#[tokio::test]
async fn sarvam_omits_a_blank_language_so_it_auto_detects() {
    let (base, seen) = upstream(StatusCode::OK, "application/json", SARVAM_REPLY).await;
    let (_dir, state) = state();
    seed_connection(&state, "conn-sv", "sarvam", "apikey", 1, json!({"apiKey": "sv-TEST", "baseUrl": format!("{base}/speech-to-text")}));
    let (status, _) = transcribe(&state, &[("file", Some("a.wav"), &[1, 2]), ("model", None, b"sarvam/saarika:v2.5"), ("language", None, b" ")]).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!String::from_utf8_lossy(&seen.lock().unwrap()[0].3).contains("language_code"));
}

#[tokio::test]
async fn sarvam_error_keeps_its_status_and_message() {
    let (base, _) = upstream(StatusCode::FORBIDDEN, "application/json", br#"{"error":{"message":"Invalid API key"}}"#).await;
    let (_dir, state) = state();
    seed_connection(&state, "conn-sv", "sarvam", "apikey", 1, json!({"apiKey": "bad", "baseUrl": format!("{base}/speech-to-text")}));
    let (status, body) = transcribe(&state, &[("file", Some("a.wav"), &[1]), ("model", None, b"sarvam/saarika:v2.5")]).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(String::from_utf8_lossy(&body).contains("Invalid API key"), "{}", String::from_utf8_lossy(&body));
}

async fn speak(state: &crate::ApiState, body: Value) -> (StatusCode, Vec<u8>) {
    let (status, _, bytes) = post(crate::media::audio::routes(), state, "/v1/audio/speech", "application/json", body.to_string().into_bytes(), &[]).await;
    (status, bytes)
}

#[tokio::test]
async fn elevenlabs_native_output_format_goes_upstream_as_sent_on_the_residency_root() {
    let (base, seen) = upstream(StatusCode::OK, "audio/pcm", b"PCM").await;
    let (_dir, state) = state();
    // A data-residency root is given with its /v1 suffix as often as without it.
    seed_connection(&state, "conn-el", "elevenlabs", "apikey", 1, json!({"apiKey": "xi-1", "baseUrl": format!("{base}/v1/")}));
    let (status, audio) = speak(&state, json!({"model": "elevenlabs/eleven_flash_v2_5", "voice": "Rachel", "input": "hi", "output_format": "pcm_16000", "response_format": "mp3"})).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&audio));
    assert_eq!(audio, b"PCM");
    let seen = seen.lock().unwrap();
    let (path, query, headers, body) = &seen[0];
    assert_eq!((path.as_str(), query.as_str()), ("/v1/text-to-speech/Rachel", "output_format=pcm_16000"));
    assert_eq!(headers["xi-api-key"], "xi-1");
    assert_eq!(serde_json::from_slice::<Value>(body).unwrap()["model_id"], "eleven_flash_v2_5");
}

#[tokio::test]
async fn elevenlabs_ignores_an_output_format_that_is_not_native() {
    let (base, seen) = upstream(StatusCode::OK, "audio/mpeg", b"MP3").await;
    let (_dir, state) = state();
    seed_connection(&state, "conn-el", "elevenlabs", "apikey", 1, json!({"apiKey": "xi-1", "baseUrl": base}));
    for format in ["flac_44100", "pcm", "pcm_x", "mp3_44100_128_9", "../etc"] {
        let (status, _) = speak(&state, json!({"model": "elevenlabs/eleven_flash_v2_5", "voice": "Rachel", "input": "hi", "output_format": format})).await;
        assert_eq!(status, StatusCode::OK, "{format}");
    }
    assert!(seen.lock().unwrap().iter().all(|(_, query, _, _)| query == "output_format=mp3_44100_128"));
}

#[tokio::test]
async fn elevenlabs_upstream_error_reaches_the_client() {
    let (base, _) = upstream(StatusCode::UNAUTHORIZED, "application/json", br#"{"detail":{"message":"invalid xi key"}}"#).await;
    let (_dir, state) = state();
    seed_connection(&state, "conn-el", "elevenlabs", "apikey", 1, json!({"apiKey": "xi-bad", "baseUrl": base}));
    let (status, body) = speak(&state, json!({"model": "elevenlabs/eleven_flash_v2_5", "voice": "Rachel", "input": "hi", "output_format": "ulaw_8000"})).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(String::from_utf8_lossy(&body).contains("invalid xi key"));
}
