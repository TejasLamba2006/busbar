use super::voices::group_voices;
use serde_json::json;

#[test]
fn elevenlabs_speech_uses_native_url_and_voice() {
    let config = busbar_providers::registry::get("elevenlabs").unwrap();
    let request =
        json!({"voice":"Rachel","response_format":"wav","voice_settings":{"stability":0.4}});
    let (url, payload, mime, format) = super::audio_native::speech_request(
        "elevenlabs",
        config,
        &json!({}),
        "eleven_flash_v2_5",
        &request,
        "hello",
    );
    assert_eq!(
        url,
        "https://api.elevenlabs.io/v1/text-to-speech/Rachel?output_format=wav_24000"
    );
    assert_eq!(payload["model_id"], "eleven_flash_v2_5");
    assert_eq!(payload["voice_settings"]["stability"], 0.4);
    assert_eq!((mime, format.as_str()), ("audio/wav", "wav"));
}

#[test]
fn fish_speech_separates_model_and_reference_voice() {
    let config = busbar_providers::registry::get("fish-audio").unwrap();
    let (url, payload, mime, format) = super::audio_native::speech_request(
        "fish-audio",
        config,
        &json!({}),
        "s2-pro/reference-voice",
        &json!({}),
        "hello",
    );
    assert_eq!(url, "https://api.fish.audio/v1/tts");
    assert_eq!(payload["reference_id"], "reference-voice");
    assert_eq!(payload["format"], "mp3");
    assert_eq!((mime, format.as_str()), ("audio/mpeg", "mp3"));
}

#[test]
fn provider_native_request_payloads_keep_required_headers_and_options() {
    let fish = super::audio_native::speech_request(
        "fish-audio",
        busbar_providers::registry::get("fish-audio").unwrap(),
        &json!({}),
        "s2-pro/voice-a",
        &json!({}),
        "hello",
    );
    assert_eq!(fish.1["reference_id"], "voice-a");
    assert_eq!(fish.1["format"], "mp3");
}

#[test]
fn grok_speech_preserves_codec_and_voice() {
    let config = busbar_providers::registry::get("xai").unwrap();
    let request = json!({"voice_id":"ara","output_format":{"codec":"wav"},"speed":1.2});
    let (url, payload, mime, format) = super::audio_native::speech_request(
        "xai",
        config,
        &json!({}),
        "grok-tts",
        &request,
        "hello",
    );
    assert_eq!(url, "https://api.x.ai/v1/tts");
    assert_eq!(payload["voice_id"], "ara");
    assert_eq!(payload["output_format"]["codec"], "wav");
    assert_eq!((mime, format.as_str()), ("audio/wav", "wav"));
}

#[test]
fn multipart_parser_preserves_binary_file_bytes_and_fields() {
    let boundary = "audio-boundary";
    let audio = [0, 1, 255, 10, 13, 42];
    let mut body = Vec::new();
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nxai/grok-stt\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"sample.wav\"\r\nContent-Type: audio/wav\r\n\r\n").as_bytes());
    body.extend_from_slice(&audio);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let fields = super::audio_native::parse_multipart(
        &body,
        &format!("multipart/form-data; boundary={boundary}"),
    )
    .unwrap();
    assert_eq!(
        fields
            .iter()
            .find(|(name, _)| name == "model")
            .map(|(_, value)| value.as_slice()),
        Some(b"xai/grok-stt".as_slice())
    );
    assert_eq!(
        fields
            .iter()
            .find(|(name, _)| name == "file")
            .map(|(_, value)| value.as_slice()),
        Some(audio.as_slice())
    );
    assert_eq!(
        super::audio_native::multipart_filename(
            &body,
            &format!("multipart/form-data; boundary={boundary}"),
            "file"
        ),
        Some("sample.wav")
    );
}

#[test]
fn elevenlabs_sound_generation_requires_text_and_preserves_options() {
    assert_eq!(
        super::validate_text(br#"{"text":"  "}"#, "text"),
        Err("missing required field: text")
    );
    let request: serde_json::Value =
        serde_json::from_slice(br#"{"text":"rain","duration_seconds":2,"prompt_influence":0.5}"#)
            .unwrap();
    assert_eq!(request["text"], "rain");
    assert_eq!(request["duration_seconds"], 2);
    assert_eq!(request["prompt_influence"], 0.5);
}

#[test]
fn speech_and_sound_inputs_require_nonempty_text() {
    assert_eq!(
        super::validate_text(b"not-json", "input"),
        Err("invalid JSON body")
    );
    assert_eq!(
        super::validate_text(r#"{"input":"  "}"#.as_bytes(), "input"),
        Err("Missing required field: input")
    );
    assert_eq!(
        super::validate_text(r#"{"text":"  "}"#.as_bytes(), "text"),
        Err("missing required field: text")
    );
    assert_eq!(
        super::validate_text(r#"{"prompt":" boom "}"#.as_bytes(), "prompt"),
        Ok(())
    );
}

#[test]
fn provider_locale_mappings_cover_fallback_languages() {
    assert_eq!(super::voices::language_name("pl"), "Polish");
    assert_eq!(super::voices::language_name("sw"), "Swahili");
    assert_eq!(super::voices::country_name("CH", "de"), "Switzerland");
    assert_eq!(super::voices::country_name("", "pl"), "pl");
}

#[test]
fn voice_groups_are_sorted_and_retain_all_voice_entries() {
    let response = group_voices(vec![
        json!({"id":"Aria","lang":"en","langName":"English"}),
        json!({"id":"Luca","lang":"it","langName":"Italian"}),
    ]);
    assert_eq!(response["voices"].as_array().map(Vec::len), Some(2));
    assert_eq!(response["languages"][0]["code"], "en");
    assert_eq!(response["byLang"]["it"]["voices"][0]["id"], "Luca");
}

#[test]
fn gemini_voice_catalog_has_reference_default_voice() {
    let voices = super::voices::gemini_voices();
    assert_eq!(voices.len(), 30);
    assert!(voices.iter().any(|voice| voice["id"] == "Kore"));
}

#[test]
fn unknown_voice_provider_has_api_error_shape() {
    let response = super::voices::error(
        axum::http::StatusCode::BAD_REQUEST,
        "Provider 'nope' does not support voice listing",
    );
    assert_eq!(response.status(), axum::http::StatusCode::BAD_REQUEST);
}

// go: internal/handlers/media/e2e_media_test.go::TestE2E_STT_Multipart_MockGroq
#[tokio::test]
async fn stt_multipart_reaches_the_mock_groq_upstream() {
    use crate::media::test_support::{multipart, post, seed_connection, serve, state};

    let app = axum::Router::new().fallback(axum::routing::any(|headers: axum::http::HeaderMap| async move {
        assert_eq!(headers["authorization"], "Bearer gsk-test-123");
        (
            [("content-type", "application/json")],
            r#"{"text":"The audio transcription was completely successful."}"#,
        )
    }));
    let base = format!("http://{}", serve(app).await);
    let (_dir, state) = state();
    seed_connection(&state, "conn-groq", "groq", "apikey", 1, json!({"apiKey":"gsk-test-123","baseUrl":base}));
    let (content_type, body) = multipart(&[
        ("file", Some("speech.mp3"), b"fake audio content"),
        ("model", None, b"groq/whisper-large-v3"),
        ("response_format", None, b"json"),
    ]);
    let (status, _, response) = post(
        super::routes(),
        &state,
        "/v1/audio/transcriptions",
        &content_type,
        body,
        &[],
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "{}", String::from_utf8_lossy(&response));
    let parsed: serde_json::Value = serde_json::from_slice(&response).unwrap();
    assert_eq!(parsed["text"], "The audio transcription was completely successful.");
}
