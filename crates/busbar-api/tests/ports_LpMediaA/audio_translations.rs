//! Ports of `audio_translations_test.go` through the engine router.

use crate::support::*;
use serde_json::json;

async fn translation(state: &busbar_api::ApiState, content_type: &str, body: Vec<u8>) -> Out {
    post(engine(), state, "/v1/audio/translations", content_type, body, &[]).await
}

fn translation_body(model: Option<&str>) -> (String, Vec<u8>) {
    let mut parts = vec![Part::File("file", "speech.mp3", Some("audio/mpeg"), b"dummy mp3 audio")];
    if let Some(model) = model { parts.push(Part::Field("model", model)); }
    multipart(&parts)
}

// go: internal/handlers/media/audio_translations_test.go::TestHandleAudioTranslations_ForwardsMultipart
#[tokio::test]
async fn forwards_translation_multipart_and_resolved_model() {
    let (base, log) = mock(|seen| {
        assert!(seen.path.ends_with("/v1/audio/translations"), "{}", seen.path);
        assert!(seen.header("content-type").starts_with("multipart/form-data"));
        assert!(seen.text().contains("name=\"model\"\r\n\r\nwhisper-1"));
        json_reply(200, r#"{"text":"hello world"}"#)
    }).await;
    let (_dir, state) = state();
    seed_connection(&state, "openai-translations", "openai", "apikey", 1, json!({"apiKey":"sk-test","baseUrl":base}));
    let (content_type, body) = translation_body(Some("openai/whisper-1"));
    let out = translation(&state, &content_type, body).await;
    assert_eq!(out.0, 200, "{}", text(&out));
    assert!(text(&out).contains("hello world"));
    assert_eq!(log.len(), 1);
}

// go: internal/handlers/media/audio_translations_test.go::TestHandleAudioTranslations_DefaultModelResolves
#[tokio::test]
async fn resolves_default_translation_model() {
    let (base, log) = mock(|seen| {
        assert!(seen.path.ends_with("/v1/audio/translations"));
        json_reply(200, r#"{"text":"ok"}"#)
    }).await;
    let (_dir, state) = state();
    seed_connection(&state, "openai-default-translation", "openai", "apikey", 1, json!({"apiKey":"sk-test","baseUrl":base}));
    let (content_type, body) = translation_body(None);
    let out = translation(&state, &content_type, body).await;
    assert_eq!(out.0, 200, "{}", text(&out));
    assert_eq!(log.len(), 1);
}

// go: internal/handlers/media/audio_translations_test.go::TestHandleAudioTranslations_MalformedMultipartRefused
#[tokio::test]
async fn refuses_truncated_translation_multipart() {
    let (base, log) = mock_json(r#"{"text":"unexpected"}"#).await;
    let (_dir, state) = state();
    seed_connection(&state, "openai-bad-translation", "openai", "apikey", 1, json!({"apiKey":"sk-test","baseUrl":base}));
    let body = b"--boundary\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.mp3\"\r\n\r\npartial audio".to_vec();
    let out = translation(&state, "multipart/form-data; boundary=boundary", body).await;
    assert_eq!(out.0, 400, "{}", text(&out));
    assert!(text(&out).contains("malformed media request body"), "{}", text(&out));
    assert_eq!(log.len(), 0);
}
