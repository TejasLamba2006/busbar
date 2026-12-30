//! The requests expected here are the ones the real services accepted on 31 December 2026.

use std::sync::{Arc, Mutex};

use axum::{
    Router,
    body::Bytes,
    http::{HeaderMap, Method, StatusCode, Uri},
    routing::any,
};
use serde_json::{Value, json};

use super::{root, sarvam_language, sarvam_voices, soniox_words, voice_rows};
use crate::media::test_support::{multipart, post, seed_connection, serve, state};

#[derive(Clone)]
struct Seen {
    line: String,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl Seen {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).expect("a JSON body")
    }
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

type Log = Arc<Mutex<Vec<Seen>>>;

/// A provider that answers with what `reply` makes of the request line and the call number.
async fn upstream(reply: impl Fn(&str, usize) -> (u16, Vec<u8>) + Clone + Send + Sync + 'static) -> (String, Log) {
    let log = Log::default();
    let seen = log.clone();
    let app = Router::new().fallback(any(move |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| {
        let (reply, seen) = (reply.clone(), seen.clone());
        async move {
            let line = format!("{method} {uri}");
            let mut seen = seen.lock().unwrap();
            let (status, answer) = reply(&line, seen.len());
            seen.push(Seen { line, headers, body: body.to_vec() });
            (StatusCode::from_u16(status).unwrap(), answer)
        }
    }));
    (format!("http://{}", serve(app).await), log)
}

fn account(state: &crate::ApiState, provider: &str, base: &str) {
    seed_connection(state, "speech", provider, "apikey", 1, json!({"apiKey": "key-TEST", "baseUrl": base}));
}

async fn speak(state: &crate::ApiState, body: Value) -> (StatusCode, HeaderMap, Vec<u8>) {
    post(crate::media::audio::routes(), state, "/v1/audio/speech", "application/json", body.to_string().into_bytes(), &[]).await
}

async fn transcribe(state: &crate::ApiState, fields: &[(&str, &str)]) -> (StatusCode, Value) {
    let mut parts: Vec<(&str, Option<&str>, &[u8])> = vec![("file", Some("a.mp3"), b"AUDIO")];
    parts.extend(fields.iter().map(|(name, value)| (*name, None, value.as_bytes())));
    let (content_type, body) = multipart(&parts);
    let (status, _, answer) =
        post(crate::media::audio::routes(), state, "/v1/audio/transcriptions", &content_type, body, &[]).await;
    (status, serde_json::from_slice(&answer).unwrap_or(Value::Null))
}

#[tokio::test]
async fn each_provider_gets_speech_requests_in_its_own_words() {
    for (request, line, header, want) in [
        (
            json!({"model": "soniox/tts-rt-v2", "input": "नमस्ते", "voice": "Daniel", "speed": 1.2, "reduce_silence": true}),
            "POST /tts",
            ("authorization", "Bearer key-TEST"),
            json!({"model": "tts-rt-v2", "text": "नमस्ते", "voice": "Daniel", "language": "hi", "audio_format": "mp3", "speed": 1.2, "reduce_silence": true}),
        ),
        (
            json!({"model": "smallest/lightning_v3.1_pro/aviraj", "input": "hi", "language": "hi-IN", "response_format": "wav", "sample_rate": 44100}),
            "POST /waves/v1/tts",
            ("authorization", "Bearer key-TEST"),
            json!({"model": "lightning_v3.1_pro", "text": "hi", "voice_id": "aviraj", "language": "hi", "output_format": "wav", "sample_rate": 44100}),
        ),
        (
            json!({"model": "sarvam/bulbul:v4-flash", "input": "hi", "language": "hi", "speed": 1.5, "response_format": "opus"}),
            "POST /text-to-speech/stream",
            ("api-subscription-key", "key-TEST"),
            json!({"model": "bulbul:v4-flash", "text": "hi", "language_code": "hi-IN", "pace": 1.5, "output_audio_codec": "opus", "speech_sample_rate": 24000}),
        ),
    ] {
        let (base, log) = upstream(|_, _| (200, b"SOUND".to_vec())).await;
        let (_dir, state) = state();
        let provider = request["model"].as_str().unwrap().split('/').next().unwrap().to_owned();
        account(&state, &provider, &base);
        let (status, _, audio) = speak(&state, request).await;
        assert_eq!((status, audio.as_slice()), (StatusCode::OK, b"SOUND".as_slice()), "{provider}");
        let seen = log.lock().unwrap()[0].clone();
        assert_eq!(seen.line, line);
        assert_eq!(seen.headers[header.0], header.1, "{provider}");
        assert_eq!(seen.json(), want, "{provider}");
    }
}

#[tokio::test]
async fn a_format_the_provider_lacks_is_refused_before_it_is_billed() {
    let (base, log) = upstream(|_, _| (200, b"SOUND".to_vec())).await;
    let (_dir, state) = state();
    account(&state, "smallest", &base);
    let (status, _, body) =
        speak(&state, json!({"model": "smallest/lightning_v3.1_pro", "input": "hi", "response_format": "opus"})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(String::from_utf8_lossy(&body).contains("use mp3 or wav"));
    assert!(log.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_refusal_keeps_the_providers_status_and_words() {
    for (provider, model, body) in [
        ("soniox", "tts-rt-v2", r#"{"error_code":400,"error_message":"Invalid voice 'x'"}"#),
        ("smallest", "lightning_v3.1_pro", r#"{"error":[{"message":"Invalid voice 'x'"}]}"#),
        ("sarvam", "bulbul:v3", r#"{"error":{"message":"Invalid voice 'x'"}}"#),
    ] {
        let (base, _) = upstream(move |_, _| (400, body.as_bytes().to_vec())).await;
        let (_dir, state) = state();
        account(&state, provider, &base);
        let (status, _, answer) = speak(&state, json!({"model": format!("{provider}/{model}"), "input": "hi"})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{provider}");
        let answer: Value = serde_json::from_slice(&answer).unwrap();
        assert_eq!(answer["error"]["message"], "Invalid voice 'x'", "{provider}");
    }
}

/// Sarvam streams FLAC as several files in a row; players stop after the first.
#[tokio::test]
async fn sarvam_flac_comes_as_one_file() {
    let (base, log) = upstream(|_, _| (200, br#"{"audios":["U09VTkQ="]}"#.to_vec())).await;
    let (_dir, state) = state();
    account(&state, "sarvam", &base);
    let (status, headers, audio) =
        speak(&state, json!({"model": "sarvam/bulbul:v3", "input": "hi", "response_format": "flac"})).await;
    assert_eq!((status, audio.as_slice()), (StatusCode::OK, b"SOUND".as_slice()));
    assert_eq!(headers["content-type"], "audio/flac");
    assert_eq!(log.lock().unwrap()[0].line, "POST /text-to-speech");
}

/// Sarvam streams a WAV whose lengths are unknown; a saved file needs them.
#[tokio::test]
async fn a_streamed_wav_gets_its_lengths() {
    let mut wav = b"RIFF\xff\xff\xff\xffWAVEfmt \x10\0\0\0\x01\0\x01\0\0\0\0\0\0\0\0\0\x02\0\x10\0data\xff\xff\xff\xff".to_vec();
    assert_eq!(wav.len(), 44);
    wav.extend([0; 100]);
    let (base, _) = upstream(move |_, _| (200, wav.clone())).await;
    let (_dir, state) = state();
    account(&state, "sarvam", &base);
    let (_, headers, audio) =
        speak(&state, json!({"model": "sarvam/bulbul:v3", "input": "hi", "response_format": "wav"})).await;
    assert_eq!(headers["content-type"], "audio/wav");
    assert_eq!(audio[4..8], 136u32.to_le_bytes());
    assert_eq!(audio[40..44], 100u32.to_le_bytes());
}

fn soniox_reply(line: &str, call: usize) -> (u16, Vec<u8>) {
    let answer = match line {
        "POST /v1/files" => json!({"id": "f1"}),
        "POST /v1/transcriptions" => json!({"id": "t1", "status": "queued"}),
        "GET /v1/transcriptions/t1" if call < 3 => json!({"status": "processing"}),
        "GET /v1/transcriptions/t1" => json!({"status": "completed"}),
        "GET /v1/transcriptions/t1/transcript" => json!({"text": " फीचर deploy ", "tokens": [
            {"text": "फी", "start_ms": 0, "end_ms": 100, "speaker": "1", "language": "hi"},
            {"text": "चर", "start_ms": 100, "end_ms": 300, "speaker": "1", "language": "hi"},
            {"text": " deploy", "start_ms": 400, "end_ms": 900, "speaker": "1", "language": "en"},
        ]}),
        _ => return (204, Vec::new()),
    };
    (200, answer.to_string().into_bytes())
}

async fn deletions(log: &Log) -> Vec<String> {
    for _ in 0..100 {
        let lines: Vec<String> =
            log.lock().unwrap().iter().map(|seen| seen.line.clone()).filter(|line| line.starts_with("DELETE")).collect();
        if lines.len() == 2 {
            return lines;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("the recording was not deleted: {:?}", log.lock().unwrap().iter().map(|seen| seen.line.clone()).collect::<Vec<_>>());
}

#[tokio::test]
async fn soniox_transcribes_with_hints_and_deletes_the_recording() {
    let (base, log) = upstream(soniox_reply).await;
    let (_dir, state) = state();
    account(&state, "soniox", &base);
    let (status, answer) = transcribe(&state, &[
        ("model", "soniox/stt-async-v6"), ("language", "hi-IN, en"), ("prompt", "A release call"),
        ("keyterms", "Busbar, deploy"), ("response_format", "verbose_json"),
    ])
    .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["text"], "फीचर deploy");
    assert_eq!(answer["language"], "hi");
    assert_eq!(answer["words"][0], json!({"word": "फीचर", "start": 0.0, "end": 0.3, "speaker": "1"}));
    assert_eq!(answer["words"][1]["word"], "deploy");
    let job = log.lock().unwrap()[1].json();
    assert_eq!(job["file_id"], "f1");
    assert_eq!(job["language_hints"], json!(["hi", "en"]));
    assert_eq!(job["context"], json!({"terms": ["Busbar", "deploy"], "text": "A release call"}));
    assert_eq!(deletions(&log).await, ["DELETE /v1/transcriptions/t1", "DELETE /v1/files/f1"]);
}

#[tokio::test]
async fn soniox_deletes_the_recording_after_a_failure_too() {
    let (base, log) = upstream(|line, call| {
        if line == "GET /v1/transcriptions/t1" {
            (200, br#"{"status":"error","error_message":"Audio is damaged"}"#.to_vec())
        } else {
            soniox_reply(line, call)
        }
    })
    .await;
    let (_dir, state) = state();
    account(&state, "soniox", &base);
    let (status, answer) = transcribe(&state, &[("model", "soniox/stt-async-v6")]).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(answer["error"]["message"], "Audio is damaged");
    deletions(&log).await;
}

/// A key bound to another region has no Indian detection; Smallest's own detection is next.
#[tokio::test]
async fn smallest_falls_back_when_a_detection_is_not_enabled() {
    let (base, log) = upstream(|line, _| {
        if line.contains("multi-indic") {
            (400, br#"{"message":"Language 'multi-indic' has not been enabled in this region."}"#.to_vec())
        } else {
            (200, br#"{"transcription":"hello","words":[],"gender":"male"}"#.to_vec())
        }
    })
    .await;
    let (_dir, state) = state();
    account(&state, "smallest", &base);
    let (status, answer) =
        transcribe(&state, &[("model", "smallest/pulse"), ("keyterms", "deploy:2,backup"), ("gender_detection", "true")]).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer, json!({"text": "hello", "gender": "male"}));
    let log = log.lock().unwrap();
    assert_eq!(log.len(), 2);
    assert_eq!(log[1].line, "POST /waves/v1/stt/?model=pulse&gender_detection=true&keywords=deploy%3A2%2Cbackup");
    assert_eq!(log[1].body, b"AUDIO");
}

#[tokio::test]
async fn sarvam_gets_the_mode_and_the_key_terms_as_json() {
    let (base, log) = upstream(|_, _| (200, br#"{"transcript":"ok","language_code":"hi-IN"}"#.to_vec())).await;
    let (_dir, state) = state();
    account(&state, "sarvam", &base);
    let (status, _) = transcribe(&state, &[
        ("model", "sarvam/saaras:v4"), ("language", "hi"), ("mode", "codemix"), ("keyterms", "deploy, backup"),
    ])
    .await;
    assert_eq!(status, StatusCode::OK);
    let form = log.lock().unwrap()[0].text();
    for (name, value) in [("mode", "codemix"), ("language_code", "hi-IN"), ("keyterms", r#"["deploy","backup"]"#)] {
        assert!(form.contains(&format!("name=\"{name}\"\r\n\r\n{value}\r\n")), "{name}: {form}");
    }
}

#[test]
fn addresses_and_languages_are_read_in_every_spelling() {
    for (provider, base, want) in [
        ("sarvam", "https://api.sarvam.ai/v1/chat/completions", "https://api.sarvam.ai"),
        ("elevenlabs", "https://api.in.residency.elevenlabs.io/v1/", "https://api.in.residency.elevenlabs.io"),
        ("smallest", "https://api.smallest.ai/waves/v1", "https://api.smallest.ai"),
        ("soniox", "", "https://api.soniox.com"),
    ] {
        assert_eq!(root(provider, &json!({"baseUrl": base})), want);
    }
    assert_eq!(root("elevenlabs", &json!({"providerSpecificData": {"region": "in"}})), "https://api.in.residency.elevenlabs.io");
    assert_eq!(root("soniox", &json!({"region": "eu"})), "https://api.eu.soniox.com");
    assert_eq!(root("soniox", &json!({"region": "us"})), "https://api.soniox.com");
    assert_eq!(root("elevenlabs", &json!({"region": "evil.example/"})), "https://api.elevenlabs.io");
    for (language, want) in [("hi", Some("hi-IN")), ("EN-us", Some("en-IN")), ("or", Some("od-IN")), ("auto", None), ("hi,en", None), ("", None)] {
        assert_eq!(sarvam_language(language).as_deref(), want, "{language}");
    }
}

#[test]
fn a_new_speaker_starts_a_new_word() {
    let tokens = [json!({"text": "ha", "speaker": "1"}), json!({"text": "llo", "speaker": "2"})];
    assert_eq!(soniox_words(&tokens).len(), 2);
}

#[test]
fn voice_lists_carry_what_the_picker_filters_on() {
    let smallest = voice_rows("smallest", &json!({"voices": [{"voiceId": "meher", "displayName": "Meher", "tags": {
        "gender": "female", "accent": "indian", "age": "young", "usecases": ["Educational"], "recommendedLanguages": ["hindi", "english"]}}]}));
    assert_eq!(smallest.len(), 2);
    assert_eq!((&smallest[0]["lang"], &smallest[0]["langName"]), (&json!("hi"), &json!("Hindi")));
    assert_eq!(smallest[0]["description"], "Educational, young");
    let soniox = voice_rows("soniox", &json!({"models": [{"voices": [{"id": "Daniel", "gender": "male", "description": "Low"}]}]}));
    assert_eq!(soniox[0]["lang"], "multi");
    let sarvam = sarvam_voices();
    let find = |id: &str| sarvam.iter().find(|row| row["id"] == id).unwrap_or_else(|| panic!("{id}"));
    assert_eq!(find("ishita_en_customer")["name"], "Ishita");
    assert_eq!(find("ishita_en_customer")["langName"], "English");
    assert_eq!((&find("shubh")["model"], &find("shubh")["lang"]), (&json!("bulbul:v3"), &json!("multi")));
}
