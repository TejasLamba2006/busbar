//! Go `internal/handlers/media/multimodal_test.go`, through the engine router.

use std::sync::{Arc, Mutex};

use axum::{
    Router,
    body::{Body, Bytes, to_bytes},
    http::{HeaderMap, Method, Request, StatusCode, Uri},
    response::Response as AxumResponse,
    routing::any,
};
use busbar_api::ApiState;
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::support::{Resp, state};

#[derive(Clone)]
struct Cap {
    path: String,
    headers: HeaderMap,
    body: Vec<u8>,
}

type Caps = Arc<Mutex<Vec<Cap>>>;

/// Loopback upstream answering every request with `status`, `content_type` and `body`.
async fn upstream(status: u16, content_type: &'static str, body: &'static str) -> (String, Caps) {
    let caps: Caps = Arc::default();
    let seen = caps.clone();
    let app = Router::new().fallback(any(
        move |_method: Method, uri: Uri, headers: HeaderMap, bytes: Bytes| {
            let seen = seen.clone();
            async move {
                seen.lock().unwrap().push(Cap {
                    path: uri.path().to_owned(),
                    headers,
                    body: bytes.to_vec(),
                });
                AxumResponse::builder()
                    .status(status)
                    .header("content-type", content_type)
                    .body(Body::from(body))
                    .unwrap()
            }
        },
    ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(listener, app).await.ok();
    });
    (url, caps)
}

fn last(caps: &Caps) -> Cap {
    caps.lock().unwrap().last().cloned().expect("upstream saw no request")
}

fn seed(state: &ApiState, id: &str, provider: &str, api_key: &str, base_url: &str) {
    let data = json!({"apiKey": api_key, "baseUrl": base_url});
    state
        .repo
        .create_provider_connection(id, provider, "apikey", id, Some(1), data.as_object().unwrap())
        .unwrap();
}

async fn post(state: &ApiState, path: &str, content_type: &str, body: &str) -> Resp {
    let request = Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", content_type)
        .body(Body::from(body.to_owned()))
        .unwrap();
    let response = busbar_api::routes()
        .engine
        .with_state(state.clone())
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    Resp {
        status,
        headers,
        bytes,
    }
}

async fn post_json(state: &ApiState, path: &str, body: &str) -> Resp {
    post(state, path, "application/json", body).await
}

// go: internal/handlers/media/multimodal_test.go::TestHandleImages_Success
#[tokio::test]
async fn handle_images_success() {
    let (url, caps) = upstream(
        200,
        "application/json",
        r#"{"created":1,"data":[{"url":"https://example.com/img.png"}]}"#,
    )
    .await;
    let (_file, state) = state();
    seed(&state, "conn-1", "openai", "sk-test", &url);

    let resp = post_json(
        &state,
        "/images/generations",
        r#"{"model":"openai/dall-e-3","prompt":"a cat"}"#,
    )
    .await;
    assert_eq!(resp.status, StatusCode::OK, "{}", resp.text());
    let seen = last(&caps);
    assert!(seen.path.ends_with("/images/generations"), "{}", seen.path);
    assert_eq!(seen.headers["authorization"], "Bearer sk-test");
    assert_eq!(resp.json()["data"].as_array().map(Vec::len), Some(1));
}

// go: internal/handlers/media/multimodal_test.go::TestHandleImages_MissingModel
#[tokio::test]
async fn handle_images_missing_model() {
    let (_file, state) = state();
    let resp = post_json(&state, "/images/generations", "{}").await;
    assert_eq!(resp.status, StatusCode::BAD_REQUEST);
}

// go: internal/handlers/media/multimodal_test.go::TestHandleImages_UpstreamError
#[tokio::test]
async fn handle_images_upstream_error() {
    let (url, _caps) = upstream(400, "application/json", r#"{"error":"invalid prompt"}"#).await;
    let (_file, state) = state();
    seed(&state, "conn-1", "openai", "sk-test", &url);

    let resp = post_json(&state, "/images/generations", r#"{"model":"openai/dall-e-3"}"#).await;
    assert_eq!(resp.status, StatusCode::BAD_REQUEST, "{}", resp.text());
}

// go: internal/handlers/media/multimodal_test.go::TestHandleAudioSpeech_Success
#[tokio::test]
async fn handle_audio_speech_success() {
    let (url, caps) = upstream(200, "audio/mpeg", "ID3fakeaudio").await;
    let (_file, state) = state();
    seed(&state, "conn-1", "openai", "sk-test", &url);

    let resp = post_json(
        &state,
        "/audio/speech",
        r#"{"model":"openai/tts-1","input":"hello","voice":"alloy"}"#,
    )
    .await;
    assert_eq!(resp.status, StatusCode::OK, "{}", resp.text());
    assert!(last(&caps).path.ends_with("/audio/speech"));
    assert_eq!(resp.headers["content-type"], "audio/mpeg");
    assert_eq!(resp.text(), "ID3fakeaudio");
}

// go: internal/handlers/media/multimodal_test.go::TestHandleAudioSpeech_MissingModel
#[tokio::test]
async fn handle_audio_speech_missing_model() {
    let (_file, state) = state();
    let resp = post_json(&state, "/audio/speech", r#"{"input":"hi"}"#).await;
    assert_eq!(resp.status, StatusCode::BAD_REQUEST);
}

fn multipart_model(model: &str) -> String {
    format!(
        "--boundary\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\n{model}\r\n--boundary--\r\n"
    )
}

const MULTIPART: &str = "multipart/form-data; boundary=boundary";

// go: internal/handlers/media/multimodal_test.go::TestHandleAudioTranscriptions_Success
#[tokio::test]
async fn handle_audio_transcriptions_success() {
    let (url, caps) = upstream(200, "application/json", r#"{"text":"hello world"}"#).await;
    let (_file, state) = state();
    seed(&state, "conn-1", "openai", "sk-test", &url);

    let resp = post(
        &state,
        "/audio/transcriptions",
        MULTIPART,
        &multipart_model("openai/whisper-1"),
    )
    .await;
    assert_eq!(resp.status, StatusCode::OK, "{}", resp.text());
    let seen = last(&caps);
    assert!(seen.path.ends_with("/audio/transcriptions"), "{}", seen.path);
    assert!(
        seen.headers["content-type"]
            .to_str()
            .unwrap()
            .starts_with("multipart/form-data")
    );
    assert_eq!(seen.headers["authorization"], "Bearer sk-test");
    assert_eq!(resp.json()["text"], "hello world");
}

// go: internal/handlers/media/multimodal_test.go::TestHandleAudioTranscriptions_MissingModel
#[tokio::test]
async fn handle_audio_transcriptions_missing_model() {
    let (_file, state) = state();
    let body = "--boundary\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.mp3\"\r\n\r\nbinary\r\n--boundary--\r\n";
    let resp = post(&state, "/audio/transcriptions", MULTIPART, body).await;
    assert_eq!(resp.status, StatusCode::BAD_REQUEST);
}

// go: internal/handlers/media/multimodal_test.go::TestHandleVideoGenerations_Success
#[tokio::test]
async fn handle_video_generations_success() {
    let (url, caps) = upstream(200, "application/json", r#"{"id":"vid-abc123","status":"pending"}"#).await;
    let (_file, state) = state();
    seed(&state, "conn-1", "openai", "sk-test", &url);

    let resp = post_json(
        &state,
        "/videos/generations",
        r#"{"model":"openai/video-test","prompt":"a cat jumping"}"#,
    )
    .await;
    assert_eq!(resp.status, StatusCode::OK, "{}", resp.text());
    assert_eq!(resp.json()["id"], "vid-abc123");
    assert_eq!(last(&caps).path, "/v1/videos/generations");
}

// go: internal/handlers/media/multimodal_test.go::TestHandleVideoGenerations_MissingModel
#[tokio::test]
async fn handle_video_generations_missing_model() {
    let (_file, state) = state();
    let resp = post_json(&state, "/videos/generations", r#"{"prompt":"test"}"#).await;
    assert_eq!(resp.status, StatusCode::BAD_REQUEST);
}

// go: internal/handlers/media/multimodal_test.go::TestHandleVideoEdits_Success
#[tokio::test]
async fn handle_video_edits_success() {
    let (url, caps) = upstream(200, "application/json", r#"{"id":"vid-edt456","status":"pending"}"#).await;
    let (_file, state) = state();
    seed(&state, "conn-1", "openai", "sk-test", &url);

    let resp = post_json(
        &state,
        "/videos/edits",
        r#"{"model":"openai/video-test-edits","video":"vid-abc123","prompt":"make it faster"}"#,
    )
    .await;
    assert_eq!(resp.status, StatusCode::OK, "{}", resp.text());
    // Edits are served at their own upstream endpoint, not at /videos/generations.
    assert_eq!(last(&caps).path, "/v1/videos/edits");
}

// go: internal/handlers/media/multimodal_test.go::TestHandleVideoExtensions_Success
#[tokio::test]
async fn handle_video_extensions_success() {
    let (url, caps) = upstream(200, "application/json", r#"{"id":"vid-ext789","status":"pending"}"#).await;
    let (_file, state) = state();
    seed(&state, "conn-1", "openai", "sk-test", &url);

    let resp = post_json(
        &state,
        "/videos/extensions",
        r#"{"model":"openai/video-test-ext","video":"vid-abc123","duration":10}"#,
    )
    .await;
    assert_eq!(resp.status, StatusCode::OK, "{}", resp.text());
    assert_eq!(last(&caps).path, "/v1/videos/extensions");
}

// go: internal/handlers/media/multimodal_test.go::TestHandleVideoGenerations_xai
#[tokio::test]
async fn handle_video_generations_xai() {
    let (url, caps) = upstream(
        200,
        "application/json",
        r#"{"request_id":"xai-job-123","status":"pending"}"#,
    )
    .await;
    let (_file, state) = state();
    seed(&state, "conn-xai", "xai", "sk-xai-test", &url);

    let cases: [(&str, &str); 3] = [
        (
            "string image converted to url object",
            r#"{"model":"xai/grok-imagine-video","prompt":"animate it","image":"https://example.com/frame.jpg"}"#,
        ),
        (
            "object image preserved and reference_images forwarded",
            r#"{"model":"xai/grok-imagine-video","prompt":"animate it","image":{"url":"data:image/jpeg;base64,AAAA"},"reference_images":[{"url":"https://example.com/style.jpg"}]}"#,
        ),
        (
            "invalid image stripped",
            r#"{"model":"xai/grok-imagine-video","prompt":"animate it","image":42}"#,
        ),
    ];
    for (index, (name, body)) in cases.into_iter().enumerate() {
        let before = caps.lock().unwrap().len();
        let resp = post_json(&state, "/videos/generations", body).await;
        assert_eq!(resp.status, StatusCode::OK, "{name}: {}", resp.text());
        assert!(caps.lock().unwrap().len() > before, "{name}: no upstream call");
        let captured: Value = serde_json::from_slice(&last(&caps).body).unwrap();
        match index {
            0 => assert_eq!(captured["image"]["url"], "https://example.com/frame.jpg", "{name}"),
            1 => {
                assert_eq!(captured["image"]["url"], "data:image/jpeg;base64,AAAA", "{name}");
                assert_eq!(captured["reference_images"].as_array().map(Vec::len), Some(1), "{name}");
            }
            _ => assert!(captured.get("image").is_none(), "{name}: {captured}"),
        }
    }
}

fn seed_cloudflare(state: &ApiState, base_url: &str) {
    seed(state, "conn-cf", "cloudflare-ai", "cf-token", base_url);
}

fn assert_flux_schnell_stripped(captured: &Value, what: &str) {
    for field in ["width", "height", "size"] {
        assert!(captured.get(field).is_none(), "{field} not stripped for {what}: {captured}");
    }
    assert_eq!(captured["prompt"], "a red fox");
}

// go: internal/handlers/media/multimodal_test.go::TestHandleImages_CloudflareFluxSchnellStripsDimensions
#[tokio::test]
async fn handle_images_cloudflare_flux_schnell_strips_dimensions() {
    let (url, caps) = upstream(
        200,
        "application/json",
        r#"{"created":1,"data":[{"url":"https://example.com/flux.png"}]}"#,
    )
    .await;
    let (_file, state) = state();
    seed_cloudflare(&state, &url);

    let resp = post_json(
        &state,
        "/images/generations",
        r#"{"model":"cf/@cf/black-forest-labs/flux-1-schnell","prompt":"a red fox","size":"1024x1024","width":1024,"height":1024}"#,
    )
    .await;
    assert_eq!(resp.status, StatusCode::OK, "{}", resp.text());
    let captured: Value = serde_json::from_slice(&last(&caps).body).unwrap();
    assert_flux_schnell_stripped(&captured, "flux-1-schnell");
}

// go: internal/handlers/media/multimodal_test.go::TestHandleImages_CloudflareFlux2DevKeepsDimensions
#[tokio::test]
async fn handle_images_cloudflare_flux2_dev_keeps_dimensions() {
    let (url, caps) = upstream(
        200,
        "application/json",
        r#"{"created":1,"data":[{"url":"https://example.com/flux.png"}]}"#,
    )
    .await;
    let (_file, state) = state();
    seed_cloudflare(&state, &url);

    let resp = post_json(
        &state,
        "/images/generations",
        r#"{"model":"cf/@cf/black-forest-labs/flux-2-dev","prompt":"a red fox","size":"1024x1024","width":1024,"height":1024}"#,
    )
    .await;
    assert_eq!(resp.status, StatusCode::OK, "{}", resp.text());
    let seen = last(&caps);
    let body = String::from_utf8_lossy(&seen.body).into_owned();
    for (field, value) in [("width", "1024"), ("height", "1024"), ("prompt", "a red fox")] {
        let part = format!("name=\"{field}\"\r\n\r\n{value}\r\n");
        assert!(body.contains(&part), "{field} missing from multipart body: {body}");
    }
}

// go: internal/handlers/media/multimodal_test.go::TestHandleImages_CloudflareFluxSchnellComboStripsDimensions
#[tokio::test]
async fn handle_images_cloudflare_flux_schnell_combo_strips_dimensions() {
    let (url, caps) = upstream(
        200,
        "application/json",
        r#"{"created":1,"data":[{"url":"https://example.com/flux.png"}]}"#,
    )
    .await;
    let (_file, state) = state();
    seed_cloudflare(&state, &url);
    state
        .repo
        .create_combo(
            "flux-combo",
            "flux-combo",
            Some("image"),
            r#"["cf/@cf/black-forest-labs/flux-1-schnell"]"#,
            "",
            "fallback",
        )
        .unwrap();

    let resp = post_json(
        &state,
        "/images/generations",
        r#"{"model":"flux-combo","prompt":"a red fox","size":"1024x1024","width":1024,"height":1024}"#,
    )
    .await;
    assert_eq!(resp.status, StatusCode::OK, "{}", resp.text());
    let captured: Value = serde_json::from_slice(&last(&caps).body).unwrap();
    assert_flux_schnell_stripped(&captured, "flux-1-schnell combo member");
}
