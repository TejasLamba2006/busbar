use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use axum::{
    Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use serde_json::{Value, json};

use super::{Net, Sites, build_edge_ssml, nvidia_speech, parse_mimo_model_voice, synthesize_edge};
use crate::media::{
    PROBE,
    test_support::{
        account_state, post as post_to, seed_connection, seed_stale_account, serve, state,
    },
};

fn speech(
    state: &crate::ApiState,
    body: &str,
    headers: &[(&str, &str)],
) -> impl Future<Output = (StatusCode, HeaderMap, Vec<u8>)> {
    let state = state.clone();
    let body = body.as_bytes().to_vec();
    let headers: Vec<(String, String)> = headers
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect();
    async move {
        let headers: Vec<(&str, &str)> = headers
            .iter()
            .map(|(n, v)| (n.as_str(), v.as_str()))
            .collect();
        post_to(
            crate::media::audio::routes(),
            &state,
            "/v1/audio/speech",
            "application/json",
            body,
            &headers,
        )
        .await
    }
}

// go: internal/handlers/media/tts_synthesizers_test.go::TestTTS_EdgeTTS_Success
#[tokio::test]
async fn edge_tts_uses_the_bing_token_and_returns_audio() {
    let seen_token = Arc::new(std::sync::Mutex::new(String::new()));
    let address = serve(
        Router::new()
            .route(
                "/translator",
                get(|| async {
                    (
                        [("set-cookie", "MUID=12345; path=/")],
                        r#"<html><script>params_AbusePreventionHelper = [123456789,"mock-token-abc",3600000];</script></html>"#,
                    )
                }),
            )
            .route(
                "/tfettts",
                post(|State(seen): State<Arc<std::sync::Mutex<String>>>, body: Bytes| async move {
                    *seen.lock().unwrap() = String::from_utf8_lossy(&body).into_owned();
                    vec![0u8; 2048]
                }),
            )
            .with_state(seen_token.clone()),
    )
    .await;
    let sites = Sites {
        bing_translator: format!("http://{address}/translator"),
        bing_speech: format!("http://{address}/tfettts"),
        google_translate: String::new(),
        google_batch: String::new(),
    };
    let client = reqwest::Client::new();
    let net = Net {
        primary: None,
        direct: &client,
    };
    let audio = synthesize_edge(net, &sites, "Hello test", "en-US-AriaNeural")
        .await
        .unwrap();
    assert_eq!(audio.len(), 2048);
    assert!(seen_token.lock().unwrap().contains("mock-token-abc"));
}

// go: internal/handlers/media/tts_synthesizers_test.go::TestBuildEdgeTTSSSML_EscapesXMLCharacters
#[test]
fn ssml_escapes_xml_characters() {
    let ssml = build_edge_ssml("en-US", "Female", "en-US-AriaNeural", "AT&T <5> 'ok'");
    assert!(ssml.contains("AT&amp;T &lt;5&gt;"), "{ssml}");
    assert!(!ssml.contains("<5>"));
}

type Seen = Arc<std::sync::Mutex<Option<(HeaderMap, Value)>>>;

fn nvidia_upstream(status: StatusCode, body: &'static str) -> (Router, Arc<AtomicUsize>, Seen) {
    let calls = Arc::new(AtomicUsize::new(0));
    let seen: Seen = Arc::default();
    let router = Router::new()
        .route(
            "/",
            post(
                move |State((calls, seen)): State<(Arc<AtomicUsize>, Seen)>,
                      headers: HeaderMap,
                      request_body: Bytes| async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    *seen.lock().unwrap() = Some((
                        headers,
                        serde_json::from_slice(&request_body).unwrap_or(Value::Null),
                    ));
                    (
                        status,
                        [("content-type", "audio/wav")],
                        body_or(status, body),
                    )
                },
            ),
        )
        .with_state((calls.clone(), seen.clone()));
    (router, calls, seen)
}

fn body_or(_: StatusCode, body: &'static str) -> &'static str {
    body
}

// go: internal/handlers/media/tts_synthesizers_test.go::TestTTS_Nvidia_Transform
#[tokio::test]
async fn nvidia_payload_is_the_nim_shape() {
    let (router, _, seen) = nvidia_upstream(StatusCode::OK, "RIFF1234WAVEfmt ");
    let address = serve(router).await;
    let (_dir, state) = state();
    seed_connection(
        &state,
        "conn-nv",
        "nvidia",
        "apikey",
        1,
        json!({"apiKey": "test-nv-key", "baseUrl": format!("http://{address}")}),
    );
    let response = nvidia_speech(
        &state,
        "fastpitch/alloy",
        None,
        "Testing nvidia tts",
        "alloy",
        None,
        "json",
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let out: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(out["format"], "wav");
    let (headers, sent) = seen.lock().unwrap().clone().unwrap();
    assert_eq!(headers["authorization"], "Bearer test-nv-key");
    assert_eq!(sent["input"]["text"], "Testing nvidia tts");
    assert_eq!(sent["model"], "fastpitch");
}

// go: internal/handlers/media/tts_nvidia_retry_test.go::TestForwardNvidiaTTS_StopsOnNonRetryableStatus
#[tokio::test]
async fn nvidia_stops_on_non_retryable_status() {
    let (router, calls, _) =
        nvidia_upstream(StatusCode::BAD_REQUEST, r#"{"error":"unknown voice"}"#);
    let address = serve(router).await;
    let (_dir, state) = state();
    for id in ["conn-nv-1", "conn-nv-2"] {
        seed_connection(
            &state,
            id,
            "nvidia",
            "apikey",
            1,
            json!({"apiKey": format!("nvidia-key-{id}"), "baseUrl": format!("http://{address}")}),
        );
    }
    let response = nvidia_speech(
        &state,
        "fastpitch/alloy",
        None,
        "hello",
        "missing-voice",
        None,
        "json",
    )
    .await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    assert!(String::from_utf8_lossy(&body).contains("unknown voice"));
}

// go: internal/handlers/media/tts_clear_state_test.go::TestForwardNvidiaTTS_ClearsUnavailableStateOnSuccess
#[tokio::test]
async fn nvidia_success_clears_unavailable_state() {
    let (router, _, _) = nvidia_upstream(StatusCode::OK, "RIFFfake-wav-bytes");
    let address = serve(router).await;
    let (_dir, state) = state();
    seed_stale_account(&state, "conn-tts", "nvidia", &format!("http://{address}"));
    let (status, _, body) = speech(
        &state,
        r#"{"model":"nvidia/fastpitch","input":"hello","voice":"alloy"}"#,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert_eq!(account_state(&state, "conn-tts"), (false, false, false));
}

// go: internal/handlers/media/tts_clear_state_test.go::TestForwardNvidiaTTS_ProbeDoesNotClearState
#[tokio::test]
async fn nvidia_probe_does_not_clear_state() {
    let (router, _, _) = nvidia_upstream(StatusCode::OK, "RIFFfake-wav-bytes");
    let address = serve(router).await;
    let (_dir, state) = state();
    seed_stale_account(&state, "conn-tts", "nvidia", &format!("http://{address}"));
    let (status, _, _) = PROBE
        .scope(
            true,
            speech(
                &state,
                r#"{"model":"nvidia/fastpitch","input":"hello","voice":"alloy"}"#,
                &[],
            ),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (_, has_last_error, status_error) = account_state(&state, "conn-tts");
    assert!(
        has_last_error && status_error,
        "probe cleared production state"
    );
}

fn mimo_upstream(
    handler: impl Fn(&str) -> (StatusCode, &'static str) + Clone + Send + Sync + 'static,
) -> Router {
    Router::new().route(
        "/v1/chat/completions",
        post(move |headers: HeaderMap| {
            let handler = handler.clone();
            async move {
                let (status, body) = handler(headers["authorization"].to_str().unwrap());
                (status, [("content-type", "application/json")], body)
            }
        }),
    )
}

const OK_MIMO: &str = r#"{"choices":[{"message":{"audio":{"data":"aGVsbG8=","format":"wav"}}}]}"#;

// go: internal/handlers/media/tts_clear_unavailable_lanes_test.go::TestMiMoSpeech_ClearsUnavailableStateOnSuccess
#[tokio::test]
async fn mimo_success_clears_unavailable_state_in_both_shapes() {
    let address = serve(mimo_upstream(|_| {
        (
            StatusCode::OK,
            r#"{"choices":[{"message":{"audio":{"data":"UklGRg==","format":"wav"}}}]}"#,
        )
    }))
    .await;
    for (name, body) in [
        (
            "raw",
            r#"{"model":"xiaomi-mimo/mimo-v2.5-tts","input":"hi"}"#,
        ),
        (
            "json",
            r#"{"model":"xiaomi-mimo/mimo-v2.5-tts","input":"hi","response_format":"json"}"#,
        ),
    ] {
        let (_dir, state) = state();
        let id = format!("conn-mimo-{name}");
        seed_stale_account(
            &state,
            &id,
            "xiaomi-mimo",
            &format!("http://{address}/v1/chat/completions"),
        );
        let (status, _, response) = speech(&state, body, &[]).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "{name}: {}",
            String::from_utf8_lossy(&response)
        );
        assert_eq!(account_state(&state, &id), (false, false, false), "{name}");
    }
}

// go: internal/handlers/media/tts_clear_unavailable_lanes_test.go::TestElevenLabsTTS_ClearsUnavailableStateOnSuccess
#[tokio::test]
async fn elevenlabs_success_clears_unavailable_state() {
    let address = serve(Router::new().fallback(post(|| async {
        ([("content-type", "audio/mpeg")], vec![0u8; 2048])
    })))
    .await;
    let (_dir, state) = state();
    seed_stale_account(&state, "conn-el-tts", "elevenlabs", &format!("http://{address}"));
    let (status, _, body) = speech(
        &state,
        r#"{"model":"elevenlabs/eleven_v4","input":"hello","voice":"voice123","response_format":"mp3"}"#,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert_eq!(
        account_state(&state, "conn-el-tts"),
        (false, false, false),
        "account state survived a served ElevenLabs request"
    );
}

// go: internal/handlers/media/tts_clear_unavailable_lanes_test.go::TestElevenLabsTTS_FailureKeepsUnavailableState
#[tokio::test]
async fn elevenlabs_failure_keeps_unavailable_state() {
    let address = serve(Router::new().fallback(post(|| async {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            r#"{"detail":{"message":"upstream exploded"}}"#,
        )
    })))
    .await;
    let (_dir, state) = state();
    seed_stale_account(&state, "conn-el-tts", "elevenlabs", &format!("http://{address}"));
    let (status, _, _) = speech(
        &state,
        r#"{"model":"elevenlabs/eleven_v4","input":"hello","voice":"voice123"}"#,
        &[],
    )
    .await;
    assert_ne!(status, StatusCode::OK, "expected a failure status");
    let (_, has_last_error, status_error) = account_state(&state, "conn-el-tts");
    assert!(
        has_last_error && status_error,
        "a failed request cleared the marker: lastError={has_last_error} status=error:{status_error}"
    );
}

fn xai_connection(state: &crate::ApiState, base_url: &str) {
    seed_connection(
        state,
        "conn-xai-media",
        "xai",
        "apikey",
        1,
        json!({"apiKey": "sk-xai-test", "baseUrl": base_url}),
    );
}

type SeenRequests = Arc<std::sync::Mutex<Vec<(String, String, Vec<u8>)>>>;

/// Upstream recording `(path, authorization, body)` and answering `status`, `content_type`, `body`.
async fn xai_upstream(
    status: StatusCode,
    content_type: &'static str,
    reply: &'static [u8],
) -> (String, SeenRequests) {
    let seen: SeenRequests = Arc::default();
    let log = seen.clone();
    let address = serve(Router::new().fallback(axum::routing::any(
        move |uri: axum::http::Uri, headers: HeaderMap, body: Bytes| {
            let log = log.clone();
            async move {
                log.lock().unwrap().push((
                    uri.path().to_owned(),
                    headers["authorization"].to_str().unwrap().to_owned(),
                    body.to_vec(),
                ));
                (status, [("content-type", content_type)], reply)
            }
        },
    )))
    .await;
    (format!("http://{address}"), seen)
}

// go: internal/handlers/media/xai_media_test.go::TestXAITTS_GrokWirePayload
#[tokio::test]
async fn xai_tts_uses_the_grok_wire_payload() {
    let (url, seen) = xai_upstream(StatusCode::OK, "audio/mpeg", &[0u8; 2048]).await;
    let (_dir, state) = state();
    xai_connection(&state, &url);
    let (status, headers, body) = speech(
        &state,
        r#"{"model":"xai/grok-tts","input":"Hello","response_format":"mp3"}"#,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let (path, auth, sent) = seen.lock().unwrap().last().cloned().unwrap();
    assert!(path == "/" || path.is_empty(), "path = {path:?}, want the connection base URL root");
    assert_eq!(auth, "Bearer sk-xai-test");
    assert_eq!(headers["content-type"], "audio/mpeg");
    let payload: Value = serde_json::from_slice(&sent).unwrap();
    assert_eq!(payload["text"], "Hello");
    assert_eq!(payload["voice_id"], "eve", "the default voice");
    assert_eq!(payload["language"], "auto");
    assert_eq!(payload["output_format"]["codec"], "mp3");
}

// go: internal/handlers/media/xai_media_test.go::TestXAITTS_VoiceAndJSONEnvelope
#[tokio::test]
async fn xai_tts_voice_and_json_envelope() {
    let (url, seen) = xai_upstream(StatusCode::OK, "audio/wav", b"RIFFfake-wav").await;
    let (_dir, state) = state();
    xai_connection(&state, &url);
    // voice inside the model id, wav codec from response_format
    let (status, headers, body) = speech(
        &state,
        r#"{"model":"xai/grok-tts/aria","input":"Hi","response_format":"wav"}"#,
        &[],
    )
    .await;
    assert!(status == StatusCode::OK && headers["content-type"] == "audio/wav", "{status} {headers:?}");
    assert_eq!(body, b"RIFFfake-wav");
    let sent: Value = serde_json::from_slice(&seen.lock().unwrap().last().unwrap().2).unwrap();
    assert_eq!(sent["voice_id"], "aria");

    // response_format=json wraps the audio in the base64 envelope
    let (status, _, body) = speech(
        &state,
        r#"{"model":"xai/grok-tts","input":"Hi","response_format":"json"}"#,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    use base64::Engine as _;
    let envelope: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(envelope["format"], "mp3");
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(envelope["audio"].as_str().unwrap())
        .unwrap();
    assert_eq!(decoded, b"RIFFfake-wav");
}

// go: internal/handlers/media/xai_media_test.go::TestXAITTS_Refusals
#[tokio::test]
async fn xai_tts_refuses_unknown_codec_and_model() {
    let (_dir, state) = state();
    xai_connection(&state, "http://127.0.0.1:1");
    let (status, _, body) = speech(
        &state,
        r#"{"model":"xai/grok-tts","input":"Hi","response_format":"flac"}"#,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "codec refusal");
    assert!(String::from_utf8_lossy(&body).contains("Unsupported Grok speech output format"));
    let (status, _, body) = speech(&state, r#"{"model":"xai/grok-9","input":"Hi"}"#, &[]).await;
    let body = String::from_utf8_lossy(&body);
    assert!(
        status == StatusCode::BAD_REQUEST && body.contains("Unsupported Grok speech model"),
        "model refusal: {status} {body}"
    );
}

// go: internal/handlers/media/xai_media_test.go::TestXAITTS_UpstreamErrorMessage
#[tokio::test]
async fn xai_tts_upstream_error_keeps_status_and_message() {
    let (url, _) = xai_upstream(
        StatusCode::TOO_MANY_REQUESTS,
        "application/json",
        br#"{"error":{"message":"rate limited"}}"#,
    )
    .await;
    let (_dir, state) = state();
    xai_connection(&state, &url);
    let (status, _, body) = speech(
        &state,
        r#"{"model":"xai/grok-tts","input":"Hi","response_format":"mp3"}"#,
        &[],
    )
    .await;
    let body = String::from_utf8_lossy(&body);
    assert!(
        status == StatusCode::TOO_MANY_REQUESTS && body.contains("rate limited"),
        "expected 429 rate limited, got {status} {body}"
    );
}

// go: internal/handlers/media/tts_forward_test.go::TestForwardTTS_DoesNotHijackElevenPrefixedNonElevenModel
#[tokio::test]
async fn eleven_prefixed_non_eleven_model_is_not_hijacked() {
    let (_dir, state) = state();
    let (_, _, body) = speech(
        &state,
        r#"{"model":"custom-provider/eleven_test","input":"hello"}"#,
        &[],
    )
    .await;
    let body = String::from_utf8_lossy(&body);
    assert!(!body.contains("elevenlabs"), "eleven_ prefixed model was hijacked to elevenlabs: {body}");
    assert!(body.contains("custom-provider"), "expected custom-provider in response, got: {body}");
}

// go: internal/handlers/media/multimodal_test.go::TestHandleAudioSpeech_MiMo
#[tokio::test]
async fn mimo_uses_the_chat_completions_contract() {
    let seen: Arc<std::sync::Mutex<Option<Value>>> = Arc::default();
    let capture = seen.clone();
    let address = serve(Router::new().route(
        "/v1/chat/completions",
        post(move |headers: HeaderMap, body: Bytes| {
            let capture = capture.clone();
            async move {
                assert_eq!(headers["authorization"], "Bearer sk-mimo");
                *capture.lock().unwrap() = serde_json::from_slice(&body).ok();
                ([("content-type", "application/json")], OK_MIMO)
            }
        }),
    ))
    .await;
    let (_dir, state) = state();
    seed_connection(
        &state,
        "conn-mimo",
        "xiaomi-mimo",
        "apikey",
        1,
        json!({"apiKey": "sk-mimo", "baseUrl": format!("http://{address}/v1/chat/completions")}),
    );
    let (status, headers, body) = speech(
        &state,
        r#"{"model":"mimo/mimo-v2.5-tts/冰糖","input":"hello world","language":"English","style":"cheerful"}"#,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert_eq!(headers["content-type"], "audio/wav");
    assert_eq!(body, b"hello");
    let sent = seen.lock().unwrap().clone().unwrap();
    assert_eq!(sent["model"], "mimo-v2.5-tts");
    assert_eq!(sent["stream"], false);
    assert_eq!(sent["messages"][0]["role"], "user");
    assert!(
        sent["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("Speak in English")
    );
    assert_eq!(sent["messages"][1]["role"], "assistant");
    assert_eq!(sent["audio"], json!({"format": "wav", "voice": "冰糖"}));
}

// go: internal/handlers/media/media_forward_rotation_test.go::TestForwardMiMoSpeech_ConnectionRotation
#[tokio::test]
async fn mimo_rotates_on_429_and_401_and_respects_pinning() {
    const BODY: &str = r#"{"model":"xiaomi-mimo/mimo-v2.5-tts","input":"hello"}"#;
    let hits = |first: &Arc<AtomicUsize>, second: &Arc<AtomicUsize>| {
        (first.load(Ordering::SeqCst), second.load(Ordering::SeqCst))
    };
    let counted = |failure: (StatusCode, &'static str)| {
        let (first, second) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let (a, b) = (first.clone(), second.clone());
        let router = mimo_upstream(move |auth| match auth {
            "Bearer sk-mimo-1" => {
                a.fetch_add(1, Ordering::SeqCst);
                failure
            }
            "Bearer sk-mimo-2" => {
                b.fetch_add(1, Ordering::SeqCst);
                (StatusCode::OK, OK_MIMO)
            }
            _ => (StatusCode::UNAUTHORIZED, ""),
        });
        (router, first, second)
    };
    let seed = |state: &crate::ApiState, address: std::net::SocketAddr| {
        for (index, id) in ["conn-mimo-1", "conn-mimo-2"].into_iter().enumerate() {
            seed_connection(
                state,
                id,
                "xiaomi-mimo",
                "apikey",
                index as i64 + 1,
                json!({"apiKey": format!("sk-mimo-{}", index + 1), "baseUrl": format!("http://{address}/v1/chat/completions")}),
            );
        }
    };

    // 429: rotate, then the failed account stays locked
    let (router, first, second) = counted((
        StatusCode::TOO_MANY_REQUESTS,
        r#"{"error":{"message":"quota exceeded"}}"#,
    ));
    let address = serve(router).await;
    let (_dir, state) = state();
    seed(&state, address);
    let (status, _, body) = speech(&state, BODY, &[]).await;
    assert_eq!(
        (status, body.as_slice()),
        (StatusCode::OK, b"hello".as_slice())
    );
    assert_eq!(hits(&first, &second), (1, 1));
    let (status, _, body) = speech(&state, BODY, &[]).await;
    assert_eq!(
        (status, body.as_slice()),
        (StatusCode::OK, b"hello".as_slice())
    );
    assert_eq!(hits(&first, &second), (1, 2));

    // 401: rotate unpinned, but a pinned connection does not rotate
    let (router, first, second) = counted((
        StatusCode::UNAUTHORIZED,
        r#"{"error":{"message":"invalid api key"}}"#,
    ));
    let address = serve(router).await;
    let (_dir, state) = crate::media::test_support::state();
    seed(&state, address);
    let (status, _, _) = speech(&state, BODY, &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(hits(&first, &second), (1, 1));
    first.store(0, Ordering::SeqCst);
    second.store(0, Ordering::SeqCst);
    let (_dir, state) = crate::media::test_support::state();
    seed(&state, address);
    let (status, _, body) = speech(&state, BODY, &[("x-connection-id", "conn-mimo-1")]).await;
    assert_eq!(
        status,
        StatusCode::BAD_GATEWAY,
        "{}",
        String::from_utf8_lossy(&body)
    );
    assert_eq!(hits(&first, &second), (1, 0));
}

#[test]
fn mimo_model_voice_split() {
    assert_eq!(
        parse_mimo_model_voice(""),
        ("mimo-v2.5-tts".into(), "mimo_default".into())
    );
    assert_eq!(
        parse_mimo_model_voice("mimo-v2.5-tts/冰糖"),
        ("mimo-v2.5-tts".into(), "冰糖".into())
    );
    assert_eq!(
        parse_mimo_model_voice("other/voice"),
        ("other".into(), "voice".into())
    );
}

// go: internal/handlers/media/tts_synthesizers_test.go::TestDoDirectOrClient_RewindsPostBodyAndHonorsCancel
#[tokio::test]
async fn direct_fallback_rewinds_the_body_and_honours_cancel() {
    use tokio::io::AsyncReadExt;
    // A listener that accepts and never answers: the "failing" transport.
    let dead_proxy = |hits: Arc<AtomicUsize>| async move {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                hits.fetch_add(1, Ordering::SeqCst);
                let mut sink = [0u8; 1024];
                let _ = stream.read(&mut sink).await;
                drop(stream); // reset: transport-level failure
            }
        });
        reqwest::Client::builder()
            .proxy(reqwest::Proxy::all(format!("http://{address}")).unwrap())
            .build()
            .unwrap()
    };

    // rewinds POST body on direct retry
    let got = Arc::new(std::sync::Mutex::new(String::new()));
    let sink = got.clone();
    let address = serve(Router::new().route(
        "/",
        post(move |body: Bytes| {
            let sink = sink.clone();
            async move {
                *sink.lock().unwrap() = String::from_utf8_lossy(&body).into_owned();
                "ok"
            }
        }),
    ))
    .await;
    let failing = dead_proxy(Arc::default()).await;
    let direct = reqwest::Client::new();
    let net = Net {
        primary: Some(&failing),
        direct: &direct,
    };
    let url = format!("http://{address}/");
    let response = net
        .send(|client| client.post(&url).body("hello-post-body"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(&*got.lock().unwrap(), "hello-post-body");

    // does not retry when the caller is cancelled
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    let server = serve(Router::new().route(
        "/",
        get(move || {
            let counter = counter.clone();
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                "ok"
            }
        }),
    ))
    .await;
    let hang = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hang_address = hang.local_addr().unwrap();
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok(connection) = hang.accept().await {
            held.push(connection);
        }
    });
    let hanging = reqwest::Client::builder()
        .proxy(reqwest::Proxy::all(format!("http://{hang_address}")).unwrap())
        .build()
        .unwrap();
    let net = Net {
        primary: Some(&hanging),
        direct: &direct,
    };
    let url = format!("http://{server}/");
    let cancelled = tokio::time::timeout(
        std::time::Duration::from_millis(200),
        net.send(|client| client.get(&url)),
    )
    .await;
    assert!(
        cancelled.is_err(),
        "the request must still be in flight when cancelled"
    );
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "direct retry ran after cancel"
    );

    // a nil client makes exactly one direct attempt
    let attempts = Arc::new(AtomicUsize::new(0));
    let failing_direct = dead_proxy(attempts.clone()).await;
    let net = Net {
        primary: None,
        direct: &failing_direct,
    };
    assert!(
        net.send(|client| client.get("http://example.invalid/"))
            .await
            .is_err()
    );
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
}

/// One NVIDIA attempt on a connection whose production model lock is set; the probe and real-traffic
/// variants differ only in the surrounding context.
async fn nvidia_locked_attempt(probe: bool) -> bool {
    let (router, _, _) = nvidia_upstream(StatusCode::OK, "RIFFfake-wav-bytes");
    let address = serve(router).await;
    let (_dir, state) = state();
    seed_connection(
        &state,
        "conn-nv",
        "nvidia",
        "apikey",
        1,
        json!({"apiKey": "test-nv-key", "baseUrl": format!("http://{address}")}),
    );
    state
        .repo
        .lock_connection_model("conn-nv", "fastpitch/alloy", 3600, 2)
        .unwrap();
    let connection = state.repo.get_provider_connection_by_id("conn-nv").unwrap().unwrap();
    let data: Value = serde_json::from_str(&connection.data).unwrap();
    let attempt = super::nvidia_attempt(
        &state,
        &connection,
        &data,
        "fastpitch/alloy",
        "probe",
        "alloy",
        None,
        "json",
    );
    let served = if probe {
        PROBE.scope(true, attempt).await
    } else {
        attempt.await
    };
    assert!(served.is_ok(), "the attempt must succeed");
    state
        .repo
        .is_connection_model_locked("conn-nv", "fastpitch/alloy")
        .unwrap()
}

// go: internal/handlers/media/model_probe_readonly_test.go::TestProbeTTS_SuccessKeepsProductionLock
#[tokio::test]
async fn probe_success_keeps_the_production_lock() {
    assert!(nvidia_locked_attempt(true).await, "probe cleared the production model lock");
}

// go: internal/handlers/media/model_probe_readonly_test.go::TestProbeTTS_ProductionSuccessStillUnlocks
#[tokio::test]
async fn production_success_still_unlocks() {
    assert!(
        !nvidia_locked_attempt(false).await,
        "REGRESSION: production success no longer clears the lock"
    );
}
