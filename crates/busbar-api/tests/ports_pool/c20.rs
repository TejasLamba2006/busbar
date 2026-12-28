//! Go `internal/handlers/media/systemone_test.go`, through the engine router.
//!
//! The other c20 ports sit beside the private code they check: `tts_test.rs` (ElevenLabs state,
//! forwarding), `vision_image_download.rs`, `voices.rs`.

use std::sync::{Arc, Mutex};

use axum::{
    Router,
    body::{Body, Bytes, to_bytes},
    http::{HeaderMap, Request, StatusCode},
    response::Response as AxumResponse,
    routing::any,
};
use serde_json::json;
use tower::ServiceExt;

use crate::support::{Resp, state};

// go: internal/handlers/media/systemone_test.go::TestHandleSystemone_Opencode_Mock
#[tokio::test]
async fn systemone_opencode_mock() {
    let seen: Arc<Mutex<Vec<HeaderMap>>> = Arc::default();
    let log = seen.clone();
    let app = Router::new().fallback(any(move |headers: HeaderMap, _body: Bytes| {
        let log = log.clone();
        async move {
            log.lock().unwrap().push(headers);
            AxumResponse::builder()
                .status(200)
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"model":"jev-1.13-free","answers":{"is_urgent":{"type":"noul","noul":0.04}}}"#,
                ))
                .unwrap()
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(listener, app).await.ok();
    });

    let (_file, state) = state();
    state
        .repo
        .create_provider_connection(
            "conn-oc-1",
            "opencode",
            "none",
            "OpenCode Free",
            Some(1),
            json!({"baseUrl": url}).as_object().unwrap(),
        )
        .unwrap();

    let request = Request::builder()
        .method("POST")
        .uri("/v1/systemone")
        .header("content-type", "application/json")
        .body(Body::from(
            r#"{"model":"oc/jev-1.13-free","state":"The server is responding normally.","questions":{"is_urgent":{"type":"noul","instructions":"Urgent?"}}}"#,
        ))
        .unwrap();
    let response = busbar_api::routes()
        .engine
        .with_state(state.clone())
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let resp = Resp {
        status,
        headers: HeaderMap::new(),
        bytes,
    };
    assert_eq!(resp.status, StatusCode::OK, "{}", resp.text());
    let headers = seen.lock().unwrap().last().cloned().expect("upstream saw no request");
    assert!(
        headers["x-opencode-session"].to_str().unwrap().starts_with("ses_"),
        "expected session header starting with ses_, got {:?}",
        headers.get("x-opencode-session")
    );
    assert_eq!(headers["authorization"], "Bearer public");
    assert!(resp.text().contains("jev-1.13-free"), "{}", resp.text());
}

struct XaiSeen {
    path: String,
    auth: String,
    content_type: String,
    body: Vec<u8>,
}

/// Loopback xAI STT upstream answering 200 `reply` as JSON; every request is recorded.
async fn xai_upstream(reply: &'static str) -> (String, Arc<Mutex<Vec<XaiSeen>>>) {
    let seen: Arc<Mutex<Vec<XaiSeen>>> = Arc::default();
    let log = seen.clone();
    let app = Router::new().fallback(any(move |uri: axum::http::Uri, headers: HeaderMap, body: Bytes| {
        let log = log.clone();
        async move {
            let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned();
            log.lock().unwrap().push(XaiSeen {
                path: uri.path().to_owned(),
                auth: header("authorization"),
                content_type: header("content-type"),
                body: body.to_vec(),
            });
            AxumResponse::builder()
                .status(200)
                .header("content-type", "application/json")
                .body(Body::from(reply))
                .unwrap()
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(listener, app).await.ok();
    });
    (url, seen)
}

fn xai_state(base_url: &str) -> (tempfile::NamedTempFile, busbar_api::ApiState) {
    let (file, state) = state();
    state
        .repo
        .create_provider_connection(
            "conn-xai-media",
            "xai",
            "apikey",
            "XAI Media Test",
            Some(1),
            json!({"apiKey": "sk-xai-test", "baseUrl": base_url}).as_object().unwrap(),
        )
        .unwrap();
    (file, state)
}

/// The multipart body a browser sends: file part first, then `fields`, then `repeat` values.
fn xai_stt_request(fields: &[(&str, &str)], repeat: &[(&str, &[&str])], file: &[u8]) -> (Vec<u8>, String) {
    let boundary = "xaiTestBoundary";
    let mut body = Vec::new();
    body.extend_from_slice(
        format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"clip.wav\"\r\nContent-Type: application/octet-stream\r\n\r\n").as_bytes(),
    );
    body.extend_from_slice(file);
    body.extend_from_slice(b"\r\n");
    let mut field = |name: &str, value: &str| {
        body.extend_from_slice(
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n").as_bytes(),
        );
    };
    for (name, value) in fields {
        field(name, value);
    }
    for (name, values) in repeat {
        for value in *values {
            field(name, value);
        }
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    (body, format!("multipart/form-data; boundary={boundary}"))
}

async fn transcribe(state: &busbar_api::ApiState, body: Vec<u8>, content_type: &str) -> Resp {
    let request = Request::builder()
        .method("POST")
        .uri("/audio/transcriptions")
        .header("content-type", content_type)
        .body(Body::from(body))
        .unwrap();
    let response = busbar_api::routes().engine.with_state(state.clone()).oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    Resp { status, headers, bytes }
}

fn position(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|window| window == needle)
}

// go: internal/handlers/media/xai_media_test.go::TestXaiSTT_UpstreamContract
#[tokio::test]
async fn xai_stt_upstream_contract() {
    let (url, seen) = xai_upstream(r#"{"text":"hello from grok","duration":2.5}"#).await;
    let (_file, state) = xai_state(&url);
    let (body, content_type) = xai_stt_request(
        &[("model", "xai/grok-voice-transcribe-2.0"), ("language", "en")],
        &[],
        &[1, 2, 3, 4],
    );
    let resp = transcribe(&state, body, &content_type).await;
    assert_eq!(resp.status, StatusCode::OK, "{}", resp.text());
    let seen = seen.lock().unwrap();
    let upstream = seen.last().expect("upstream saw no request");
    assert!(upstream.path == "/" || upstream.path.is_empty(), "path = {:?}", upstream.path);
    assert_eq!(upstream.auth, "Bearer sk-xai-test");
    assert!(upstream.content_type.starts_with("multipart/form-data") && upstream.content_type.contains("boundary="));
    // model part first, file part last (upstream transcribeXai order)
    let model = position(&upstream.body, b"name=\"model\"");
    let language = position(&upstream.body, b"name=\"language\"");
    let file = position(&upstream.body, b"name=\"file\"");
    assert!(
        matches!((model, language, file), (Some(m), Some(l), Some(f)) if m < l && l < f),
        "part order wrong: model={model:?} language={language:?} file={file:?}"
    );
    assert!(position(&upstream.body, b"grok-voice-transcribe-2.0").is_some());
    assert!(position(&upstream.body, &[1, 2, 3, 4]).is_some());
    assert_eq!(resp.json()["text"], "hello from grok");
}

// go: internal/handlers/media/xai_media_test.go::TestXaiSTT_FormatsAndRefusals
#[tokio::test]
async fn xai_stt_formats_and_refusals() {
    // verbose_json renames word text
    let (url, _) = xai_upstream(r#"{"text":"hi","words":[{"text":"hi","start":0.0,"end":0.4}]}"#).await;
    let (_file, state) = xai_state(&url);
    let (body, content_type) = xai_stt_request(
        &[("model", "xai/grok-voice-transcribe-2.0"), ("response_format", "verbose_json")],
        &[],
        &[1],
    );
    let resp = transcribe(&state, body, &content_type).await;
    assert_eq!(resp.status, StatusCode::OK, "{}", resp.text());
    let words = resp.json()["words"].as_array().cloned().unwrap_or_default();
    assert!(words.len() == 1 && words[0]["word"] == "hi", "words = {words:?}");

    // text format answers plain text
    let (url, _) = xai_upstream(r#"{"text":"plain answer"}"#).await;
    let (_file, state) = xai_state(&url);
    let (body, content_type) = xai_stt_request(
        &[("model", "xai/grok-voice-transcribe-2.0"), ("response_format", "text")],
        &[],
        &[1],
    );
    let resp = transcribe(&state, body, &content_type).await;
    assert!(resp.status == StatusCode::OK && resp.text() == "plain answer", "{} {}", resp.status, resp.text());

    const MODEL: (&str, &str) = ("model", "xai/grok-voice-transcribe-2.0");
    type Refusal<'a> = (&'a str, Vec<(&'a str, &'a str)>, Vec<(&'a str, &'a [&'a str])>, &'a str);
    let refusals: [Refusal; 5] = [
        ("unsupported response format", vec![MODEL, ("response_format", "srt")], vec![], "json, text, and verbose_json"),
        ("streaming refused", vec![MODEL, ("stream", "true")], vec![], "without streaming"),
        ("segment timestamps refused", vec![MODEL], vec![("timestamp_granularities", &["segment"])], "word timestamps"),
        ("empty parameter refused", vec![MODEL, ("language", "")], vec![], "Invalid xAI transcription parameter: language"),
        ("duplicate parameter refused", vec![MODEL], vec![("language", &["en", "fr"])], "Invalid xAI transcription parameter: language"),
    ];
    for (name, fields, repeat, want) in refusals {
        let (_file, state) = xai_state("http://127.0.0.1:1");
        let (body, content_type) = xai_stt_request(&fields, &repeat, &[1, 2]);
        let resp = transcribe(&state, body, &content_type).await;
        assert_eq!(resp.status, StatusCode::BAD_REQUEST, "{name}: {}", resp.text());
        assert!(resp.text().contains(want), "{name}: body = {:?}, want substring {want:?}", resp.text());
    }

    // empty file refused
    let (_file, state) = xai_state("http://127.0.0.1:1");
    let (body, content_type) = xai_stt_request(&[MODEL], &[], &[]);
    let resp = transcribe(&state, body, &content_type).await;
    assert!(
        resp.status == StatusCode::BAD_REQUEST && resp.text().contains("Expected a non-empty audio file"),
        "expected empty-file refusal, got {} {}",
        resp.status,
        resp.text()
    );
}
