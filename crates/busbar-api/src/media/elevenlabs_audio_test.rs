use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

use axum::{
    Router,
    body::Bytes,
    http::{HeaderMap, StatusCode},
    routing::any,
};
use serde_json::{Value, json};

use crate::{
    ApiState,
    media::test_support::{post, seed_connection, serve, state},
};

const MP3: &[u8] = &[0xFF, 0xFB, 0x90, 0x01];

type Hits = (Arc<AtomicUsize>, Arc<AtomicUsize>);

fn hits() -> Hits {
    (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)))
}

fn counts(hits: &Hits) -> (usize, usize) {
    (hits.0.load(Ordering::SeqCst), hits.1.load(Ordering::SeqCst))
}

/// An upstream keyed on `xi-api-key`: `sk-el-1` and `sk-el-2` get their own scripted answer.
async fn keyed_upstream(
    first: (StatusCode, &'static str, &'static [u8]),
    second: (StatusCode, &'static str, &'static [u8]),
) -> (String, Hits) {
    let counted = hits();
    let seen = counted.clone();
    let app = Router::new().fallback(any(move |headers: HeaderMap| {
        let seen = seen.clone();
        async move {
            let (index, (status, content_type, body)) = match headers["xi-api-key"].to_str().unwrap() {
                "sk-el-1" => (0, first),
                "sk-el-2" => (1, second),
                other => panic!("unexpected api key {other:?}"),
            };
            let counter = if index == 0 { &seen.0 } else { &seen.1 };
            counter.fetch_add(1, Ordering::SeqCst);
            (status, [("content-type", content_type)], body.to_vec())
        }
    }));
    (format!("http://{}", serve(app).await), counted)
}

fn seed_pair(state: &ApiState, base: &str) {
    for (id, key, priority) in [("conn-el-1", "sk-el-1", 1), ("conn-el-2", "sk-el-2", 2)] {
        seed_connection(state, id, "elevenlabs", "apikey", priority, json!({"apiKey":key,"baseUrl":base}));
    }
}

async fn send(
    state: &ApiState,
    path: &str,
    body: &str,
    headers: &[(&str, &str)],
    probe: bool,
) -> (StatusCode, Vec<u8>) {
    let router = crate::media::audio::routes();
    if !probe {
        let (status, _, bytes) =
            post(router, state, path, "application/json", body.as_bytes().to_vec(), headers).await;
        return (status, bytes);
    }
    let mut request = axum::http::Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", "application/json");
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let request = request.body(axum::body::Body::from(body.to_owned())).unwrap();
    let app = router.with_state(state.clone());
    let response = crate::media::PROBE
        .scope(true, tower::ServiceExt::oneshot(app, request))
        .await
        .unwrap();
    let status = response.status();
    (status, axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap().to_vec())
}

fn text(body: &[u8]) -> String {
    String::from_utf8_lossy(body).into_owned()
}

fn error_message(body: &[u8]) -> String {
    serde_json::from_slice::<Value>(body).unwrap()["error"]["message"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

// ---------------------------------------------------------------------------------- music

const MUSIC: &str = "/v1/audio/music";
const MUSIC_BODY: &str = r#"{"prompt":"upbeat jazz","model":"elevenlabs/music-v1"}"#;

// go: internal/handlers/media/elevenlabs_music_test.go::TestHandleAudioMusic_Success
#[tokio::test]
async fn music_success() {
    let seen = Arc::new(Mutex::new(Vec::<(String, String, String, Value)>::new()));
    let capture = seen.clone();
    let app = Router::new().fallback(any(move |uri: axum::http::Uri, headers: HeaderMap, body: Bytes| {
        let capture = capture.clone();
        async move {
            capture.lock().unwrap().push((
                uri.path().to_owned(),
                headers["xi-api-key"].to_str().unwrap().to_owned(),
                headers["content-type"].to_str().unwrap().to_owned(),
                serde_json::from_slice(&body).unwrap(),
            ));
            ([("content-type", "audio/mpeg")], "fake-mp3-data")
        }
    }));
    let base = format!("http://{}", serve(app).await);
    let (_dir, state) = state();
    seed_connection(&state, "conn-el-music", "elevenlabs", "apikey", 1, json!({"apiKey":"sk-el-TEST","baseUrl":base}));
    let body = r#"{"prompt":"upbeat jazz track","duration_seconds":30.0,"model":"elevenlabs/music-v1"}"#;
    let (status, response) = send(&state, MUSIC, body, &[], false).await;
    assert_eq!(status, StatusCode::OK, "{}", text(&response));
    assert_eq!(text(&response), "fake-mp3-data");
    let seen = seen.lock().unwrap();
    let (path, key, content_type, sent) = &seen[0];
    assert_eq!(path, "/v1/music");
    assert_eq!(key, "sk-el-TEST");
    assert_eq!(content_type, "application/json");
    assert_eq!(sent["prompt"], "upbeat jazz track");
    assert_eq!(sent["duration_seconds"], 30.0);
    assert_eq!(sent["model"], "elevenlabs/music-v1");
}

// go: internal/handlers/media/elevenlabs_music_test.go::TestHandleAudioMusic_EmptyPrompt
#[tokio::test]
async fn music_empty_prompt_is_refused() {
    let (_dir, state) = state();
    let body = r#"{"prompt":"","duration_seconds":30.0,"model":"elevenlabs/music-v1"}"#;
    let (status, response) = send(&state, MUSIC, body, &[], false).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{}", text(&response));
    assert_eq!(error_message(&response), "missing required field: prompt");
}

// go: internal/handlers/media/elevenlabs_music_test.go::TestHandleAudioMusic_NoConnection
#[tokio::test]
async fn music_without_a_connection_is_503() {
    let (_dir, state) = state();
    let body = r#"{"prompt":"upbeat jazz track","duration_seconds":30.0,"model":"elevenlabs/music-v1"}"#;
    let (status, response) = send(&state, MUSIC, body, &[], false).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{}", text(&response));
    assert_eq!(error_message(&response), "no active connection for elevenlabs");
}

// go: internal/handlers/media/elevenlabs_music_test.go::TestHandleAudioMusic_UpstreamError
#[tokio::test]
async fn music_upstream_error_is_a_502() {
    let app = Router::new().fallback(any(|| async {
        (StatusCode::UNAUTHORIZED, [("content-type", "application/json")], r#"{"detail":"Invalid API key"}"#)
    }));
    let base = format!("http://{}", serve(app).await);
    let (_dir, state) = state();
    seed_connection(&state, "conn-el-music", "elevenlabs", "apikey", 1, json!({"apiKey":"sk-el-TEST","baseUrl":base}));
    let body = r#"{"prompt":"upbeat jazz track","duration_seconds":30.0,"model":"elevenlabs/music-v1"}"#;
    let (status, response) = send(&state, MUSIC, body, &[], false).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{}", text(&response));
    assert!(serde_json::from_slice::<Value>(&response).unwrap()["error"].is_object());
}

// go: internal/handlers/media/elevenlabs_music_test.go::TestHandleAudioMusic_ConnectionRotation
#[tokio::test]
async fn music_connection_rotation() {
    let ok = (StatusCode::OK, "audio/mpeg", b"mp3-from-2".as_slice());
    let json_error = |status, body: &'static str| (status, "application/json", body.as_bytes());

    // rotates on 429 and locks the failed connection, which the follow-up request skips
    {
        let (base, counted) =
            keyed_upstream(json_error(StatusCode::TOO_MANY_REQUESTS, r#"{"detail":"quota exhausted"}"#), ok).await;
        let (_dir, state) = state();
        seed_pair(&state, &base);
        let (status, body) = send(&state, MUSIC, MUSIC_BODY, &[], false).await;
        assert_eq!((status, text(&body)), (StatusCode::OK, "mp3-from-2".to_owned()));
        assert_eq!(counts(&counted), (1, 1));
        let (status, body) = send(&state, MUSIC, MUSIC_BODY, &[], false).await;
        assert_eq!((status, text(&body)), (StatusCode::OK, "mp3-from-2".to_owned()));
        assert_eq!(counts(&counted), (1, 2), "the cooled conn-el-1 is skipped");
    }

    // rotates on 401 invalid key
    {
        let (base, counted) =
            keyed_upstream(json_error(StatusCode::UNAUTHORIZED, r#"{"detail":"Invalid API key"}"#), ok).await;
        let (_dir, state) = state();
        seed_pair(&state, &base);
        let (status, body) = send(&state, MUSIC, MUSIC_BODY, &[], false).await;
        assert_eq!((status, text(&body)), (StatusCode::OK, "mp3-from-2".to_owned()));
        assert_eq!(counts(&counted), (1, 1));
        let (status, _) = send(&state, MUSIC, MUSIC_BODY, &[], false).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(counts(&counted), (1, 2));
    }

    // does not rotate or lock on a non-retryable 400
    {
        let (base, counted) =
            keyed_upstream(json_error(StatusCode::BAD_REQUEST, r#"{"detail":"invalid prompt"}"#), ok).await;
        let (_dir, state) = state();
        seed_pair(&state, &base);
        let (status, body) = send(&state, MUSIC, MUSIC_BODY, &[], false).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY, "{}", text(&body));
        assert_eq!(counts(&counted), (1, 0));
        let (status, _) = send(&state, MUSIC, MUSIC_BODY, &[], false).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert_eq!(counts(&counted), (2, 0));
    }

    // respects the pinned x-connection-id header
    {
        let (base, counted) = keyed_upstream(
            json_error(StatusCode::TOO_MANY_REQUESTS, r#"{"detail":"rate limited"}"#),
            (StatusCode::OK, "audio/mpeg", b""),
        )
        .await;
        let (_dir, state) = state();
        seed_pair(&state, &base);
        let (status, body) = send(&state, MUSIC, MUSIC_BODY, &[("x-connection-id", "conn-el-1")], false).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY, "{}", text(&body));
        assert_eq!(counts(&counted), (1, 0));
    }

    // returns an error when every connection is exhausted
    {
        let quota = json_error(StatusCode::TOO_MANY_REQUESTS, r#"{"detail":"quota exceeded"}"#);
        let (base, counted) = keyed_upstream(quota, quota).await;
        let (_dir, state) = state();
        seed_pair(&state, &base);
        let (status, body) = send(&state, MUSIC, MUSIC_BODY, &[], false).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY, "{}", text(&body));
        assert_eq!(counts(&counted), (1, 1));
    }

    // a probe rotates without persisting the lock
    {
        let (base, counted) =
            keyed_upstream(json_error(StatusCode::TOO_MANY_REQUESTS, r#"{"detail":"quota exceeded"}"#), ok).await;
        let (_dir, state) = state();
        seed_pair(&state, &base);
        let (status, body) = send(&state, MUSIC, MUSIC_BODY, &[], true).await;
        assert_eq!(status, StatusCode::OK, "{}", text(&body));
        assert_eq!(counts(&counted), (1, 1));
        let (status, body) = send(&state, MUSIC, MUSIC_BODY, &[], false).await;
        assert_eq!(status, StatusCode::OK, "{}", text(&body));
        assert_eq!(counts(&counted), (2, 2), "the probe left conn-el-1 unlocked");
    }

    // a model-less request succeeds under strict model assignment
    {
        let app = Router::new().fallback(any(|headers: HeaderMap| async move {
            assert_eq!(headers["xi-api-key"], "sk-el-strict");
            ([("content-type", "audio/mpeg")], "mp3-strict")
        }));
        let base = format!("http://{}", serve(app).await);
        let (_dir, state) = state();
        state
            .repo
            .update_settings_raw(
                json!({"providerStrategies":{"elevenlabs":{"strictModelAssignment":true}}})
                    .as_object()
                    .unwrap(),
            )
            .unwrap();
        seed_connection(
            &state,
            "conn-el-strict",
            "elevenlabs",
            "apikey",
            1,
            json!({"apiKey":"sk-el-strict","baseUrl":base,"assignedModel":"elevenlabs/music-v1"}),
        );
        let (status, body) = send(&state, MUSIC, r#"{"prompt":"jazz"}"#, &[], false).await;
        assert_eq!((status, text(&body)), (StatusCode::OK, "mp3-strict".to_owned()));
    }
}

// ---------------------------------------------------------------------------------- sound

const SOUND: &str = "/v1/audio/sound-generation";
const SOUND_BODY: &str = r#"{"text":"cinematic boom"}"#;

// go: internal/handlers/media/elevenlabs_sound_test.go::TestHandleAudioSoundGeneration_Success
#[tokio::test]
async fn sound_generation_success() {
    let seen = Arc::new(Mutex::new(Vec::<(String, String, Value)>::new()));
    let capture = seen.clone();
    let app = Router::new().fallback(any(move |headers: HeaderMap, body: Bytes| {
        let capture = capture.clone();
        async move {
            capture.lock().unwrap().push((
                headers["xi-api-key"].to_str().unwrap().to_owned(),
                headers["content-type"].to_str().unwrap().to_owned(),
                serde_json::from_slice(&body).unwrap(),
            ));
            ([("content-type", "audio/mpeg")], MP3.to_vec())
        }
    }));
    let base = format!("http://{}", serve(app).await);
    let (_dir, state) = state();
    seed_connection(&state, "conn-el-sound", "elevenlabs", "apikey", 1, json!({"apiKey":"sk-el-sound","baseUrl":base}));
    let body = r#"{"text":"cinematic thunderclap","duration_seconds":3,"prompt_influence":0.5}"#;
    let (status, response) = send(&state, SOUND, body, &[], false).await;
    assert_eq!(status, StatusCode::OK, "{}", text(&response));
    assert_eq!(response, MP3);
    let seen = seen.lock().unwrap();
    assert_eq!(seen[0].0, "sk-el-sound");
    assert_eq!(seen[0].1, "application/json");
    assert_eq!(seen[0].2["text"], "cinematic thunderclap");
}

// go: internal/handlers/media/elevenlabs_sound_test.go::TestHandleAudioSoundGeneration_EmptyText
#[tokio::test]
async fn sound_generation_empty_text_is_refused() {
    let (_dir, state) = state();
    seed_connection(&state, "conn-el-sound", "elevenlabs", "apikey", 1, json!({"apiKey":"sk-el-sound","baseUrl":"http://127.0.0.1:1"}));
    let (status, response) = send(&state, SOUND, r#"{"text":"   "}"#, &[], false).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{}", text(&response));
}

// go: internal/handlers/media/elevenlabs_sound_test.go::TestHandleAudioSoundGeneration_NoConnection
#[tokio::test]
async fn sound_generation_without_a_connection_is_503() {
    let (_dir, state) = state();
    let (status, response) = send(&state, SOUND, r#"{"text":"boom"}"#, &[], false).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{}", text(&response));
}

// go: internal/handlers/media/elevenlabs_sound_test.go::TestHandleAudioSoundGeneration_ConnectionRotation
#[tokio::test]
async fn sound_generation_connection_rotation() {
    let ok = (StatusCode::OK, "audio/mpeg", MP3);
    let json_error = |status, body: &'static str| (status, "application/json", body.as_bytes());

    // rotates on 429 and locks the failed connection, which the follow-up request skips
    {
        let (base, counted) =
            keyed_upstream(json_error(StatusCode::TOO_MANY_REQUESTS, r#"{"detail":"quota exceeded"}"#), ok).await;
        let (_dir, state) = state();
        seed_pair(&state, &base);
        let (status, body) = send(&state, SOUND, SOUND_BODY, &[], false).await;
        assert_eq!((status, body), (StatusCode::OK, MP3.to_vec()));
        assert_eq!(counts(&counted), (1, 1));
        let (status, body) = send(&state, SOUND, SOUND_BODY, &[], false).await;
        assert_eq!((status, body), (StatusCode::OK, MP3.to_vec()));
        assert_eq!(counts(&counted), (1, 2), "the cooled conn-el-1 is skipped");
    }

    // rotates on 401 invalid key
    {
        let (base, counted) =
            keyed_upstream(json_error(StatusCode::UNAUTHORIZED, r#"{"detail":"Invalid API key"}"#), ok).await;
        let (_dir, state) = state();
        seed_pair(&state, &base);
        let (status, body) = send(&state, SOUND, SOUND_BODY, &[], false).await;
        assert_eq!((status, body), (StatusCode::OK, MP3.to_vec()));
        assert_eq!(counts(&counted), (1, 1));
        let (status, _) = send(&state, SOUND, SOUND_BODY, &[], false).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(counts(&counted), (1, 2));
    }

    // does not rotate or lock on a non-retryable 400
    {
        let bad = r#"{"detail":"invalid text"}"#;
        let (base, counted) = keyed_upstream(json_error(StatusCode::BAD_REQUEST, bad), ok).await;
        let (_dir, state) = state();
        seed_pair(&state, &base);
        let (status, body) = send(&state, SOUND, SOUND_BODY, &[], false).await;
        assert_eq!((status, text(&body)), (StatusCode::BAD_REQUEST, bad.to_owned()));
        assert_eq!(counts(&counted), (1, 0));
        let (status, _) = send(&state, SOUND, SOUND_BODY, &[], false).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(counts(&counted), (2, 0));
    }

    // respects the pinned x-connection-id header
    {
        let (base, counted) = keyed_upstream(
            json_error(StatusCode::TOO_MANY_REQUESTS, r#"{"detail":"rate limited"}"#),
            (StatusCode::OK, "audio/mpeg", b""),
        )
        .await;
        let (_dir, state) = state();
        seed_pair(&state, &base);
        let (status, body) = send(&state, SOUND, SOUND_BODY, &[("x-connection-id", "conn-el-1")], false).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{}", text(&body));
        assert_eq!(counts(&counted), (1, 0));
    }

    // returns the last upstream error when every connection is exhausted
    {
        let quota = json_error(StatusCode::TOO_MANY_REQUESTS, r#"{"detail":"quota exceeded"}"#);
        let (base, counted) = keyed_upstream(quota, quota).await;
        let (_dir, state) = state();
        seed_pair(&state, &base);
        let (status, body) = send(&state, SOUND, SOUND_BODY, &[], false).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert!(text(&body).contains("quota exceeded"), "{}", text(&body));
        assert_eq!(counts(&counted), (1, 1));
    }

    // a probe rotates without persisting the lock
    {
        let (base, counted) =
            keyed_upstream(json_error(StatusCode::TOO_MANY_REQUESTS, r#"{"detail":"quota exceeded"}"#), ok).await;
        let (_dir, state) = state();
        seed_pair(&state, &base);
        let (status, body) = send(&state, SOUND, SOUND_BODY, &[], true).await;
        assert_eq!((status, body), (StatusCode::OK, MP3.to_vec()));
        assert_eq!(counts(&counted), (1, 1));
        let (status, body) = send(&state, SOUND, SOUND_BODY, &[], false).await;
        assert_eq!(status, StatusCode::OK, "{}", text(&body));
        assert_eq!(counts(&counted), (2, 2), "the probe left conn-el-1 unlocked");
    }
}
