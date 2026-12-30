//! Batch of ported Go tests.

use std::sync::{Arc, Mutex};

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, Response, StatusCode},
    routing::any,
};
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::support::state;

async fn serve(app: axum::Router) -> std::net::SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    address
}

#[derive(Clone, Debug)]
struct Seen {
    method: String,
    path: String,
    query: String,
    headers: axum::http::HeaderMap,
    body: Vec<u8>,
}

impl Seen {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
}

async fn audio_post(state: &busbar_api::ApiState, body: &str) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let request = Request::builder()
        .method("POST")
        .uri("/v1/audio/speech")
        .header("content-type", "application/json")
        .body(Body::from(body.to_owned()))
        .unwrap();
    let response = busbar_api::media::engine_routes()
        .with_state(state.clone())
        .oneshot(request)
        .await
        .unwrap();
    let (parts, body) = response.into_parts();
    let body = to_bytes(body, usize::MAX).await.unwrap();
    (parts.status, parts.headers, body.to_vec())
}

// go: internal/handlers/media/elevenlabs_tts_test.go::TestElevenLabsTTS_VoiceAndFormat
#[tokio::test]
async fn elevenlabs_tts_uses_model_voice_and_output_format() {
    let (_file, state) = state();
    let (upstream, seen) = mock(|_| (StatusCode::OK, "a".repeat(2048))).await;
    seed(&state, "c15-el-tts", "elevenlabs", &upstream, "sk-el", json!({}));

    let (status, headers, _) = audio_post(
        &state,
        r#"{"model":"elevenlabs/eleven_v4","input":"Hello","voice":"voice123","response_format":"mp3"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "audio/mpeg");
    let request = seen.lock().unwrap().pop().unwrap();
    assert_eq!(request.method, "POST");
    assert!(request.path.ends_with("/text-to-speech/voice123"));
    assert!(request.query.contains("output_format=mp3_44100_128"));
    let payload: Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(payload["model_id"], "eleven_v4");
    assert!(payload.get("voice_settings").is_none());

    // The voice rides in the model string; opus answers with its own content type.
    let (status, headers, body) = audio_post(
        &state,
        r#"{"model":"elevenlabs/eleven_v4/inModel","input":"Hello","voice":"voice123","response_format":"opus"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert_eq!(headers["content-type"], "audio/opus");
    let request = seen.lock().unwrap().pop().unwrap();
    assert!(request.path.ends_with("/text-to-speech/inModel"), "{}", request.path);
    assert_eq!(request.json()["model_id"], "eleven_v4");
}

// A data-residency host is stored in `providerSpecificData`, where the dashboard writes it.
#[tokio::test]
async fn elevenlabs_tts_uses_the_host_in_provider_specific_data() {
    let (_file, state) = state();
    let (upstream, seen) = mock(|_| (StatusCode::OK, "a".repeat(2048))).await;
    seed(
        &state,
        "c15-el-residency",
        "elevenlabs",
        "",
        "sk-el",
        json!({"providerSpecificData": {"baseUrl": format!("{upstream}/v1/")}}),
    );
    let (status, _, body) = audio_post(
        &state,
        r#"{"model":"elevenlabs/eleven_flash_v2_5","input":"Hello","voice":"voice123","output_format":"pcm_16000"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let request = seen.lock().unwrap().pop().unwrap();
    assert!(request.path.ends_with("/v1/text-to-speech/voice123"), "{}", request.path);
    assert!(!request.path.contains("/v1/v1"), "{}", request.path);
}

// go: internal/handlers/media/elevenlabs_tts_test.go::TestElevenLabsTTS_BareVoiceFallback
#[tokio::test]
async fn elevenlabs_tts_bare_voice_uses_default_model() {
    let (_file, state) = state();
    let (upstream, seen) = mock(|_| (StatusCode::OK, "a".repeat(2048))).await;
    seed(&state, "c15-el-bare-voice", "elevenlabs", &upstream, "sk-el", json!({}));

    let (status, headers, body) = audio_post(
        &state,
        r#"{"model":"elevenlabs/voice123","input":"Hello","response_format":"json"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert_eq!(headers["content-type"], "application/json");
    let request = seen.lock().unwrap().pop().unwrap();
    assert!(request.path.ends_with("/text-to-speech/voice123"));
    assert_eq!(request.json()["model_id"], "eleven_flash_v2_5");
}

// go: internal/handlers/media/elevenlabs_tts_failover_test.go::TestElevenLabsTTS_FailoverAndClientErrors
#[tokio::test]
async fn elevenlabs_tts_failover_preserves_client_errors() {
    let (_file, state) = state();
    let (upstream, seen) = mock(|request| match request.headers.get("xi-api-key").and_then(|value| value.to_str().ok()) {
        Some("sk-el-1") => (StatusCode::TOO_MANY_REQUESTS, r#"{"detail":{"message":"rate limit reached"}}"#.into()),
        Some("sk-el-2") => (StatusCode::OK, "a".repeat(2048)),
        _ => (StatusCode::UNAUTHORIZED, String::new()),
    }).await;
    seed(&state, "c15-el-failover-1", "elevenlabs", &upstream, "sk-el-1", json!({}));
    seed(&state, "c15-el-failover-2", "elevenlabs", &upstream, "sk-el-2", json!({}));
    let body = r#"{"model":"elevenlabs/eleven_v4","input":"Hello","voice":"voice123","response_format":"mp3"}"#;

    let (status, _, audio) = audio_post(&state, body).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(audio.len(), 2048);
    {
        let requests = seen.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].headers["xi-api-key"], "sk-el-1");
        assert_eq!(requests[1].headers["xi-api-key"], "sk-el-2");
    }

    // A refused connection (transport error) rotates to the backup.
    let dead = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://{}", listener.local_addr().unwrap())
    };
    let (_file, state) = crate::support::state();
    let (backup, seen) = mock(|_| (StatusCode::OK, "a".repeat(2048))).await;
    seed(&state, "c15-el-dead-1", "elevenlabs", &dead, "sk-el-1", json!({}));
    seed(&state, "c15-el-dead-2", "elevenlabs", &backup, "sk-el-2", json!({}));
    let (status, _, audio) = audio_post(&state, body).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(audio.len(), 2048);
    assert_eq!(seen.lock().unwrap().len(), 1);

    // A 400 is the caller's error: no rotation, the upstream message reaches the client.
    let (_file, state) = crate::support::state();
    let (upstream, seen) = mock(|request| match request.headers.get("xi-api-key").and_then(|value| value.to_str().ok()) {
        Some("sk-el-1") => (StatusCode::BAD_REQUEST, r#"{"detail":{"message":"bad voice"}}"#.into()),
        _ => (StatusCode::OK, "a".repeat(2048)),
    }).await;
    seed(&state, "c15-el-400-1", "elevenlabs", &upstream, "sk-el-1", json!({}));
    seed(&state, "c15-el-400-2", "elevenlabs", &upstream, "sk-el-2", json!({}));
    let (status, _, error) = audio_post(&state, body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(String::from_utf8_lossy(&error).contains("bad voice"), "{}", String::from_utf8_lossy(&error));
    assert_eq!(seen.lock().unwrap().len(), 1);

    // Every account rate limited: the last 429 and its message come back after trying both.
    let (_file, state) = crate::support::state();
    let (upstream, seen) = mock(|_| (StatusCode::TOO_MANY_REQUESTS, r#"{"detail":{"message":"quota exceeded"}}"#.into())).await;
    seed(&state, "c15-el-429-1", "elevenlabs", &upstream, "sk-el-1", json!({}));
    seed(&state, "c15-el-429-2", "elevenlabs", &upstream, "sk-el-2", json!({}));
    let (status, _, error) = audio_post(&state, body).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(String::from_utf8_lossy(&error).contains("quota exceeded"), "{}", String::from_utf8_lossy(&error));
    assert_eq!(seen.lock().unwrap().len(), 2);
}

async fn mock<F>(reply: F) -> (String, Arc<Mutex<Vec<Seen>>>)
where
    F: Fn(&Seen) -> (StatusCode, String) + Send + Sync + 'static,
{
    let seen = Arc::new(Mutex::new(Vec::new()));
    let reply = Arc::new(reply);
    let app = Router::new().fallback(any({
        let seen = Arc::clone(&seen);
        move |request: Request<Body>| {
            let seen = Arc::clone(&seen);
            let reply = Arc::clone(&reply);
            async move {
                let (parts, body) = request.into_parts();
                let request = Seen {
                    method: parts.method.to_string(),
                    path: parts.uri.path().to_owned(),
                    query: parts.uri.query().unwrap_or_default().to_owned(),
                    headers: parts.headers,
                    body: to_bytes(body, usize::MAX).await.unwrap().to_vec(),
                };
                seen.lock().unwrap().push(request.clone());
                let (status, body) = reply(&request);
                Response::builder()
                    .status(status)
                    .header("content-type", "application/json")
                    .body(Body::from(body))
                    .unwrap()
            }
        }
    }));
    let address = serve(app).await;
    (format!("http://{address}"), seen)
}

fn seed(state: &busbar_api::ApiState, id: &str, provider: &str, base_url: &str, api_key: &str, extra: Value) {
    let mut data = json!({"apiKey": api_key, "baseUrl": base_url});
    if let (Some(target), Some(extra)) = (data.as_object_mut(), extra.as_object()) {
        target.extend(extra.clone());
    }
    state
        .repo
        .create_provider_connection(
            id,
            provider,
            "apikey",
            id,
            Some(1),
            data.as_object().unwrap(),
        )
        .unwrap();
}

fn multipart(fields: &[(&str, &str)]) -> (String, Vec<u8>) {
    let boundary = "c15-media-boundary";
    let mut body = Vec::new();
    body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.wav\"\r\nContent-Type: audio/wav\r\n\r\n").as_bytes());
    body.extend_from_slice(&[1, 2, 3, 4]);
    body.extend_from_slice(b"\r\n");
    for (name, value) in fields {
        body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n").as_bytes());
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

async fn stt_post(
    state: &busbar_api::ApiState,
    content_type: &str,
    body: Vec<u8>,
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let request = Request::builder()
        .method("POST")
        .uri("/v1/audio/transcriptions")
        .header("content-type", content_type)
        .body(Body::from(body))
        .unwrap();
    let response = busbar_api::media::engine_routes()
        .with_state(state.clone())
        .oneshot(request)
        .await
        .unwrap();
    let (parts, body) = response.into_parts();
    let body = to_bytes(body, usize::MAX).await.unwrap();
    (parts.status, parts.headers, body.to_vec())
}


// go: internal/handlers/media/elevenlabs_stt_test.go::TestHandleSTT_ElevenLabs_ForwardsScribeParams
#[tokio::test]
async fn elevenlabs_stt_normalizes_scribe_fields_and_credentials() {
    type Fields<'a> = &'a [(&'a str, &'a str)];
    let cases: [(&str, Fields, Fields, &[&str]); 8] = [
        ("bare request", &[("model", "elevenlabs/scribe_v1"), ("response_format", "json")], &[("model_id", "scribe_v1")], &["language_code", "timestamps_granularity", "tag_audio_events", "diarize", "num_speakers", "additional_formats"]),
        ("blank language", &[("model", "elevenlabs/scribe_v1"), ("language", "   ")], &[("model_id", "scribe_v1")], &["language_code"]),
        ("language maps", &[("model", "elevenlabs/scribe_v1"), ("language", "vie")], &[("model_id", "scribe_v1"), ("language_code", "vie")], &[]),
        ("valid options", &[("model", "elevenlabs/scribe_v2"), ("timestamps_granularity", "word"), ("tag_audio_events", "true"), ("num_speakers", "3")], &[("model_id", "scribe_v2"), ("timestamps_granularity", "word"), ("tag_audio_events", "true"), ("num_speakers", "3")], &[]),
        ("invalid granularity", &[("model", "elevenlabs/scribe_v1"), ("timestamps_granularity", "sentence")], &[], &["timestamps_granularity"]),
        ("false tag", &[("model", "elevenlabs/scribe_v1"), ("tag_audio_events", "false")], &[], &["tag_audio_events"]),
        ("speaker out of range", &[("model", "elevenlabs/scribe_v1"), ("num_speakers", "99")], &[], &["num_speakers"]),
        // ElevenLabs takes both, which Go did not know.
        ("diarize with a count", &[("model", "elevenlabs/scribe_v1"), ("diarize", "true"), ("num_speakers", "3")], &[("model_id", "scribe_v1"), ("diarize", "true"), ("num_speakers", "3")], &[]),
    ];
    for (index, (name, fields, expected, omitted)) in cases.into_iter().enumerate() {
        let (_file, state) = state();
        let (upstream, seen) = mock(|_| (StatusCode::OK, r#"{"text":"hello from scribe","language_code":"eng","language_probability":0.99,"words":[{"text":"hello"}]}"#.into())).await;
        seed(&state, &format!("c15-stt-{index}"), "elevenlabs", &upstream, "sk-el-TEST", json!({}));
        let (content_type, body) = multipart(fields);
        let (status, _, response) = stt_post(&state, &content_type, body).await;
        assert_eq!(status, StatusCode::OK, "{name}: {}", String::from_utf8_lossy(&response));
        let requests = seen.lock().unwrap();
        assert_eq!(requests.len(), 1, "{name}");
        let request = &requests[0];
        assert_eq!(request.headers.get("xi-api-key").and_then(|v| v.to_str().ok()), Some("sk-el-TEST"), "{name}");
        assert!(request.headers.get("authorization").is_none(), "{name}");
        assert!(String::from_utf8_lossy(&request.body).contains("filename=\"a.wav\""), "{name}");
        assert!(request.body.windows(4).any(|part| part == [1, 2, 3, 4]), "{name}");
        let wire = String::from_utf8_lossy(&request.body);
        for (field, value) in expected {
            assert!(wire.contains(&format!("name=\"{field}\"\r\n\r\n{value}\r\n")), "{name}: missing {field}={value}");
        }
        for field in omitted {
            assert!(!wire.contains(&format!("name=\"{field}\"")), "{name}: unexpected {field}");
        }
    }
}

// go: internal/handlers/media/elevenlabs_stt_test.go::TestHandleSTT_ElevenLabs_ResponseFormats
#[tokio::test]
async fn elevenlabs_stt_response_formats_request_expected_renders() {
    let cases = [
        ("srt", "srt", Some("1\n00:00:00,100 --> 00:00:00,400\nhello\n")),
        ("vtt", "srt", Some("1\n00:00:00,100 --> 00:00:00,400\nhello\n")),
        ("srt", "srt", None),
        ("verbose_json", "segmented_json", Some(r#"{"segments":[{"text":"hello from scribe","words":[{"start":0.1,"end":1.2}]}]}"#)),
        ("verbose_json", "segmented_json", None),
        ("text", "", None),
        ("json", "", None),
    ];
    for (index, (response_format, rendered, content)) in cases.into_iter().enumerate() {
        let (_file, state) = state();
        let mut response_body = json!({
            "text":"hello from scribe",
            "language_code":"eng",
            "language_probability":0.99,
            "words":[{"text":"hello"}]
        });
        if let Some(content) = content {
            response_body["additional_formats"] = json!([{"requested_format":rendered,"content":content}]);
        }
        let (upstream, seen) = mock(move |_| (StatusCode::OK, response_body.to_string())).await;
        seed(&state, &format!("c15-stt-format-{index}"), "elevenlabs", &upstream, "sk-el", json!({}));
        let (content_type, body) = multipart(&[("model", "elevenlabs/scribe_v1"), ("response_format", response_format)]);
        let (status, headers, response) = stt_post(&state, &content_type, body).await;
        assert_eq!(status, StatusCode::OK, "{response_format}");
        let wire = String::from_utf8_lossy(&seen.lock().unwrap()[0].body).into_owned();
        if rendered.is_empty() {
            assert!(!wire.contains("name=\"additional_formats\""), "{response_format}");
        } else {
            let expected = json!([{"format":rendered}]).to_string();
            assert!(wire.contains(&format!("name=\"additional_formats\"\r\n\r\n{expected}\r\n")), "{response_format}: {wire}");
            assert!(wire.contains("name=\"diarize\"\r\n\r\ntrue\r\n"), "{response_format}: ElevenLabs refuses it otherwise");
        }
        let body = String::from_utf8(response).unwrap();
        if response_format == "text" {
            assert!(headers["content-type"].to_str().unwrap().contains("text/plain"));
            assert_eq!(body, "hello from scribe");
        } else if response_format == "srt" || response_format == "vtt" {
            assert!(headers["content-type"].to_str().unwrap().contains("text/plain"));
            let want = match content {
                Some(srt) if response_format == "vtt" => format!("WEBVTT\n\n{}", srt.replace(',', ".")),
                other => other.unwrap_or("hello from scribe").to_owned(),
            };
            assert_eq!(body, want);
        } else {
            let value: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(value["text"], "hello from scribe");
            assert_eq!(value.get("segments").is_some(), response_format == "verbose_json" && content.is_some());
            if content.is_some() && response_format == "verbose_json" {
                assert_eq!(value["segments"].as_array().unwrap().len(), 1);
                assert_eq!(value["segments"][0]["text"], "hello from scribe");
            }
        }
    }
}

async fn post(state: &busbar_api::ApiState, path: &str, body: &str) -> (StatusCode, String) {
    let request = Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_owned()))
        .unwrap();
    let response = busbar_api::media::engine_routes()
        .with_state(state.clone())
        .oneshot(request)
        .await
        .unwrap();
    let (parts, body) = response.into_parts();
    let body = to_bytes(body, usize::MAX).await.unwrap();
    (parts.status, String::from_utf8_lossy(&body).into_owned())
}

// go: internal/handlers/media/embeddings_test.go::TestHandleEmbeddings_Success
#[tokio::test]
async fn embeddings_forwards_openai_request_and_returns_embedding() {
    let (_file, state) = state();
    let (upstream, seen) = mock(|_| {
        (
            StatusCode::OK,
            r#"{"object":"list","data":[{"embedding":[0.1,0.2,0.3]}]}"#.into(),
        )
    })
    .await;
    seed(&state, "c15-emb-success", "openai", &upstream, "sk-test", json!({}));

    let (status, body) = post(
        &state,
        "/v1/embeddings",
        r#"{"model":"openai/text-embedding-ada-002"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let response: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(response["object"], "list");
    assert_eq!(response["data"][0]["embedding"].as_array().unwrap().len(), 3);
    let requests = seen.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].headers["content-type"], "application/json");
    assert_eq!(requests[0].headers["authorization"], "Bearer sk-test");
    assert_eq!(requests[0].json()["model"], "text-embedding-ada-002");
}

// go: internal/handlers/media/embeddings_test.go::TestHandleEmbeddings_MissingModel
#[tokio::test]
async fn embeddings_reject_missing_model() {
    let (_file, state) = state();
    let (status, body) = post(&state, "/v1/embeddings", "{}").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["error"]["message"], "missing model");
}

// go: internal/handlers/media/embeddings_test.go::TestHandleEmbeddings_InvalidJSON
#[tokio::test]
async fn embeddings_reject_invalid_json() {
    let (_file, state) = state();
    let (status, body) = post(&state, "/v1/embeddings", "{invalid json}").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["error"]["message"], "invalid JSON body");
}

// go: internal/handlers/media/embeddings_test.go::TestHandleEmbeddings_ForwardStaticHeaders
#[tokio::test]
async fn github_embeddings_forward_static_headers_and_authorization() {
    let (_file, state) = state();
    let (upstream, seen) = mock(|_| (StatusCode::OK, r#"{"object":"list","data":[]}"#.into())).await;
    seed(&state, "c15-gh-static", "github", &upstream, "gh-token", json!({}));

    let (status, body) = post(
        &state,
        "/v1/embeddings",
        r#"{"model":"github/text-embedding-3-small"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let request = seen.lock().unwrap().pop().unwrap();
    assert_eq!(request.headers["authorization"], "Bearer gh-token");
    assert_eq!(request.headers["copilot-integration-id"], "copilot-developer-cli");
    assert_eq!(request.headers["x-github-api-version"], busbar_providers::registry::GITHUB_COPILOT_API_VERSION);
    assert_eq!(request.headers["editor-version"], format!("copilot/{}", busbar_providers::registry::github_copilot_cli_version_string()));
}

// go: internal/handlers/media/embeddings_test.go::TestHandleEmbeddings_UpstreamError
#[tokio::test]
async fn embeddings_return_upstream_error() {
    let (_file, state) = state();
    let (upstream, _) = mock(|_| (StatusCode::INTERNAL_SERVER_ERROR, r#"{"error":"upstream failed"}"#.into())).await;
    seed(&state, "c15-emb-error", "openai", &upstream, "sk-test", json!({}));

    let (status, body) = post(
        &state,
        "/v1/embeddings",
        r#"{"model":"openai/text-embedding-ada-002"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["error"], "upstream failed", "{body}");
}

// go: internal/handlers/media/embeddings_test.go::TestHandleEmbeddings_ForwardsEncodingFormatAndDimensions
#[tokio::test]
async fn embeddings_forward_format_and_dimensions_without_provider_rewrite() {
    let (_file, state) = state();
    let (upstream, seen) = mock(|_| (StatusCode::OK, r#"{"object":"list","data":[]}"#.into())).await;
    seed(&state, "c15-emb-fields", "openai", &upstream, "sk-openai", json!({}));

    let (status, body) = post(
        &state,
        "/v1/embeddings",
        r#"{"model":"openai/text-embedding-3-small","input":"hello","encoding_format":"base64","dimensions":256}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let request = seen.lock().unwrap().pop().unwrap();
    let payload: Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(payload["encoding_format"], "base64");
    assert_eq!(payload["dimensions"], 256);
    assert!(payload.get("outputDimensionality").is_none());
}

// go: internal/handlers/media/embeddings_test.go::TestHandleEmbeddings_CopilotWrapsBareStringInput
#[tokio::test]
async fn copilot_embeddings_wrap_bare_string_input() {
    let (_file, state) = state();
    let (upstream, seen) = mock(|_| (StatusCode::OK, r#"{"object":"list","data":[]}"#.into())).await;
    seed(&state, "c15-gh-wrap", "github", &upstream, "sk-token", json!({}));

    let (status, body) = post(
        &state,
        "/v1/embeddings",
        r#"{"model":"github/text-embedding-3-small","input":"hello"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let request = seen.lock().unwrap().pop().unwrap();
    let payload: Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(payload["input"], json!(["hello"]));
}

// go: internal/handlers/media/embeddings_test.go::TestHandleEmbeddings_CopilotLeavesArrayInput
#[tokio::test]
async fn copilot_embeddings_preserve_array_input() {
    let (_file, state) = state();
    let (upstream, seen) = mock(|_| (StatusCode::OK, r#"{"object":"list","data":[]}"#.into())).await;
    seed(&state, "c15-gh-array", "github", &upstream, "sk-token", json!({}));

    let (status, body) = post(
        &state,
        "/v1/embeddings",
        r#"{"model":"github/text-embedding-3-small","input":["hello","world"]}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let request = seen.lock().unwrap().pop().unwrap();
    let payload: Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(payload["input"], json!(["hello", "world"]));
}

// go: internal/handlers/media/embeddings_test.go::TestHandleEmbeddings_NonCopilotLeavesBareStringInput
#[tokio::test]
async fn non_copilot_embeddings_preserve_bare_string_input() {
    let (_file, state) = state();
    let (upstream, seen) = mock(|_| (StatusCode::OK, r#"{"object":"list","data":[]}"#.into())).await;
    seed(&state, "c15-openai-input", "openai", &upstream, "sk-openai", json!({}));

    let (status, body) = post(
        &state,
        "/v1/embeddings",
        r#"{"model":"openai/text-embedding-3-small","input":"hello"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let request = seen.lock().unwrap().pop().unwrap();
    let payload: Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(payload["input"], "hello");
}

// go: internal/handlers/media/embeddings_test.go::TestHandleEmbeddings_CopilotTokenOverride
#[tokio::test]
async fn copilot_embeddings_use_connection_copilot_token() {
    let (_file, state) = state();
    let (upstream, seen) = mock(|_| (StatusCode::OK, r#"{"object":"list","data":[]}"#.into())).await;
    seed(
        &state,
        "c15-gh-token",
        "github",
        &upstream,
        "stored-token",
        json!({"providerSpecificData":{"copilotToken":"tid=copilot-token"}}),
    );

    let (status, body) = post(
        &state,
        "/v1/embeddings",
        r#"{"model":"github/text-embedding-3-small","input":"hello"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let request = seen.lock().unwrap().pop().unwrap();
    assert_eq!(request.headers["authorization"], "Bearer tid=copilot-token");
}

// go: internal/handlers/media/embeddings_test.go::TestHandleEmbeddings_CopilotTokenIgnoredForOtherProvider
#[tokio::test]
async fn other_provider_does_not_use_copilot_token() {
    let (_file, state) = state();
    let (upstream, seen) = mock(|_| (StatusCode::OK, r#"{"object":"list","data":[]}"#.into())).await;
    seed(
        &state,
        "c15-openai-stray-gh-token",
        "openai",
        &upstream,
        "sk-openai-own-key",
        json!({"providerSpecificData":{"copilotToken":"tid=should-not-be-here"}}),
    );

    let (status, body) = post(
        &state,
        "/v1/embeddings",
        r#"{"model":"openai/text-embedding-3-small","input":"test"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let request = seen.lock().unwrap().pop().unwrap();
    assert_eq!(request.headers["authorization"], "Bearer sk-openai-own-key");
}

// go: internal/handlers/media/embeddings_test.go::TestHandleEmbeddings_CopilotTokenOverrideViaAlias
#[tokio::test]
async fn copilot_token_override_survives_gh_alias() {
    let (_file, state) = state();
    let (upstream, seen) = mock(|_| (StatusCode::OK, r#"{"object":"list","data":[]}"#.into())).await;
    seed(
        &state,
        "c15-gh-alias-token",
        "github",
        &upstream,
        "stored-token",
        json!({"providerSpecificData":{"copilotToken":"tid=copilot-token-alias"}}),
    );

    let (status, body) = post(
        &state,
        "/v1/embeddings",
        r#"{"model":"gh/text-embedding-3-small","input":"hello"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let request = seen.lock().unwrap().pop().unwrap();
    assert_eq!(request.headers["authorization"], "Bearer tid=copilot-token-alias");
}

// go: internal/handlers/media/embeddings_test.go::TestEmbeddings_ForwardGeminiOutputDimensions
#[tokio::test]
async fn gemini_embeddings_map_dimensions_to_output_dimensionality() {
    let (_file, state) = state();
    let (upstream, seen) = mock(|_| (StatusCode::OK, r#"{"object":"list","data":[]}"#.into())).await;
    seed(&state, "c15-gemini-dim", "gemini", &upstream, "gemini-key", json!({}));

    for (body, expected) in [
        (r#"{"model":"gemini/text-embedding-004","input":"hello","dimensions":1536}"#, Some(1536)),
        (r#"{"model":"gemini/text-embedding-004","input":"hello"}"#, None),
    ] {
        let (status, response) = post(&state, "/v1/embeddings", body).await;
        assert_eq!(status, StatusCode::OK, "{response}");
        let request = seen.lock().unwrap().pop().unwrap();
        let payload: Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(payload.get("outputDimensionality").and_then(Value::as_i64), expected);
    }
}

// go: internal/handlers/media/embeddings_test.go::TestEmbeddings_ForwardGeminiEncodingFormat
#[tokio::test]
async fn gemini_embeddings_preserve_encoding_format_with_dimensions() {
    let (_file, state) = state();
    let (upstream, seen) = mock(|_| (StatusCode::OK, r#"{"object":"list","data":[]}"#.into())).await;
    seed(&state, "c15-gemini-encoding", "gemini", &upstream, "gemini-key", json!({}));

    let (status, body) = post(
        &state,
        "/v1/embeddings",
        r#"{"model":"gemini/text-embedding-004","input":"hello","encoding_format":"base64","dimensions":1536}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let request = seen.lock().unwrap().pop().unwrap();
    let payload: Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(payload["encoding_format"], "base64");
    assert_eq!(payload["outputDimensionality"], 1536);
}

// go: internal/handlers/media/embeddings_multimodal_test.go::TestSetupServerRouter_MultimodalEmbeddingsAlias
#[tokio::test]
async fn multimodal_embeddings_aliases_reach_same_handler() {
    let (_file, state) = state();
    let (upstream, seen) = mock(|request| {
        assert_eq!(request.headers["content-type"], "application/json");
        (
            StatusCode::OK,
            r#"{"object":"list","data":[{"embedding":[0.1,0.2,0.3]}]}"#.into(),
        )
    })
    .await;
    seed(&state, "c15-multimodal", "openai", &upstream, "sk-test", json!({}));

    for path in ["/v1/multimodal-embeddings", "/multimodal-embeddings"] {
        let (status, body) = post(
            &state,
            path,
            r#"{"model":"openai/text-embedding-ada-002","input":"hello"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
        assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["object"], "list");
    }
    let requests = seen.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(requests.iter().all(|request| request.json()["model"] == "text-embedding-ada-002"));
}

