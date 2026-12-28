use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::post,
};
use base64::Engine;
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_tungstenite::{
    WebSocketStream, accept_async,
    tungstenite::{
        Message,
        protocol::{CloseFrame, frame::coding::CloseCode},
    },
};

use super::{
    LiveResult, PCM_MIME, live_system_instruction, live_timeout, to_live_ws_url,
    transcribe_live_socket, transcribe_rest,
};
use crate::media::test_support::{multipart, seed_connection, serve, state};

type Socket = WebSocketStream<tokio::net::TcpStream>;
type Frames = Arc<Mutex<Vec<Value>>>;

/// Stands in for the Gemini Live endpoint: records the setup frame, then lets
/// `script` drive the server side of the protocol.
async fn live_server<F, Fut>(script: F) -> (String, Frames)
where
    F: FnOnce(Socket) -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let frames: Frames = Arc::default();
    let recorded = frames.clone();
    tokio::spawn(async move {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let Ok(mut socket) = accept_async(stream).await else {
            return;
        };
        let Some(Ok(Message::Text(setup))) = socket.next().await else {
            return;
        };
        if let Ok(frame) = serde_json::from_str(setup.as_str()) {
            recorded.lock().unwrap().push(frame);
        }
        script(socket).await;
    });
    (format!("ws://{address}/v1beta/models"), frames)
}

async fn send(socket: &mut Socket, frame: Value) {
    let _ = socket.send(Message::Text(frame.to_string().into())).await;
}

/// Reads client frames until `audioStreamEnd`, invoking `on_audio` per audio chunk.
async fn drain_until_stream_end(socket: &mut Socket, mut on_audio: impl FnMut(&Value)) -> bool {
    while let Some(Ok(message)) = socket.next().await {
        let Message::Text(text) = message else {
            continue;
        };
        let Ok(frame) = serde_json::from_str::<Value>(text.as_str()) else {
            continue;
        };
        let Some(input) = frame.get("realtimeInput") else {
            continue;
        };
        if input.get("audioStreamEnd").and_then(Value::as_bool) == Some(true) {
            return true;
        }
        if let Some(audio) = input.get("audio") {
            on_audio(audio);
        }
    }
    false
}

fn no_form() -> BTreeMap<String, String> {
    BTreeMap::new()
}

// go: internal/handlers/media/gemini_live_stt_test.go::TestToLiveWSURL
#[test]
fn rest_base_becomes_the_bidi_generate_content_endpoint() {
    let endpoint = "/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent";
    assert_eq!(
        to_live_ws_url(
            "https://generativelanguage.googleapis.com/v1beta/models",
            "key-1"
        )
        .unwrap(),
        format!("wss://generativelanguage.googleapis.com{endpoint}?key=key-1")
    );
    assert_eq!(
        to_live_ws_url("https://host.example/v1beta/models/", "t").unwrap(),
        format!("wss://host.example{endpoint}?key=t")
    );
    assert!(to_live_ws_url("ftp://host/v1beta/models", "").is_err());
}

// go: internal/handlers/media/gemini_live_stt_test.go::TestTranscribeGeminiLive_StreamsAudioAndSettlesOnTurnComplete
#[tokio::test]
async fn streams_audio_and_settles_on_turn_complete() {
    let audio: Vec<u8> = [1u8, 2, 3, 4].repeat(5000);
    let received = Arc::new(Mutex::new((0usize, Vec::<String>::new(), false)));
    let observed = received.clone();
    let (url, frames) = live_server(move |mut socket| async move {
        send(&mut socket, json!({"setupComplete": {}})).await;
        let mut seen = (0usize, Vec::new(), false);
        seen.2 = drain_until_stream_end(&mut socket, |chunk| {
            let data = chunk["data"].as_str().unwrap_or_default();
            seen.0 += base64::engine::general_purpose::STANDARD
                .decode(data)
                .unwrap()
                .len();
            seen.1
                .push(chunk["mimeType"].as_str().unwrap_or_default().to_owned());
        })
        .await;
        *observed.lock().unwrap() = seen;
        for delta in ["hello ", "world"] {
            send(
                &mut socket,
                json!({"serverContent": {"inputTranscription": {"text": delta}}}),
            )
            .await;
        }
        send(
            &mut socket,
            json!({"serverContent": {"turnComplete": true}}),
        )
        .await;
    })
    .await;
    let form = BTreeMap::from([
        ("prompt".to_owned(), "transcribe".to_owned()),
        ("language".to_owned(), "id".to_owned()),
    ]);
    let result = transcribe_live_socket(&url, "live-model", "key-1", &audio, PCM_MIME, &form)
        .await
        .unwrap();
    assert_eq!(result.text, "hello world");
    assert_eq!(result.chunks, ["hello ", "world"]);
    let (bytes, mimes, ended) = received.lock().unwrap().clone();
    assert_eq!(bytes, audio.len());
    assert!(mimes.iter().all(|mime| mime == PCM_MIME));
    assert!(ended, "stream was never closed with audioStreamEnd");
    let setup = frames.lock().unwrap()[0]["setup"].clone();
    assert_eq!(setup["model"], "models/live-model");
    assert!(
        setup["generationConfig"]
            .get("inputAudioTranscription")
            .is_some()
    );
    assert_eq!(
        setup["generationConfig"]["responseModalities"],
        json!(["AUDIO"])
    );
    let instruction = setup["systemInstruction"]["parts"][0]["text"]
        .as_str()
        .unwrap();
    assert!(instruction.contains("Language: id."), "{instruction}");
}

// go: internal/handlers/media/gemini_live_stt_test.go::TestTranscribeGeminiLive_TranscriptionOnlyModel
#[tokio::test]
async fn transcription_only_model_answers_text_without_system_instruction() {
    let (url, frames) = live_server(|mut socket| async move {
        send(&mut socket, json!({"setupComplete": {}})).await;
        let _ = socket.next().await;
        send(
            &mut socket,
            json!({"serverContent": {"turnComplete": true}}),
        )
        .await;
        while socket.next().await.is_some() {}
    })
    .await;
    transcribe_live_socket(
        &url,
        "gemini-3.5-transcribe-live",
        "key-1",
        &[1, 2],
        PCM_MIME,
        &no_form(),
    )
    .await
    .unwrap();
    let setup = frames.lock().unwrap()[0]["setup"].clone();
    assert_eq!(
        setup["generationConfig"]["responseModalities"],
        json!(["TEXT"])
    );
    assert!(setup.get("systemInstruction").is_none(), "{setup}");
}

// go: internal/handlers/media/gemini_live_stt_test.go::TestTranscribeGeminiLive_PartialTranscriptOnClose
#[tokio::test]
async fn graceful_close_keeps_a_partial_transcript_but_silence_is_an_error() {
    for (delta, want_error) in [("half a sen", false), ("", true)] {
        let (url, _) = live_server(move |mut socket| async move {
            send(&mut socket, json!({"setupComplete": {}})).await;
            drain_until_stream_end(&mut socket, |_| {}).await;
            if !delta.is_empty() {
                send(
                    &mut socket,
                    json!({"serverContent": {"inputTranscription": {"text": delta}}}),
                )
                .await;
            }
            let _ = socket
                .send(Message::Close(Some(CloseFrame {
                    code: CloseCode::Normal,
                    reason: "".into(),
                })))
                .await;
        })
        .await;
        let result =
            transcribe_live_socket(&url, "live-model", "key-1", &[1, 2], PCM_MIME, &no_form())
                .await;
        match (result, want_error) {
            (Err(_), true) => {}
            (Ok(result), false) => assert_eq!(result.text, delta),
            (other, _) => panic!("delta {delta:?}: {other:?}"),
        }
    }
}

// go: internal/handlers/media/gemini_live_stt_test.go::TestTranscribeGeminiLive_ServerContentBeforeSetupIsIgnored
#[tokio::test]
async fn server_content_before_setup_is_ignored() {
    let (url, _) = live_server(|mut socket| async move {
        send(
            &mut socket,
            json!({"serverContent": {"turnComplete": true}}),
        )
        .await;
        send(&mut socket, json!({"setupComplete": {}})).await;
        drain_until_stream_end(&mut socket, |_| {}).await;
        send(
            &mut socket,
            json!({"serverContent": {"turnComplete": true}}),
        )
        .await;
    })
    .await;
    let result = transcribe_live_socket(&url, "live-model", "key-1", &[1, 2], PCM_MIME, &no_form())
        .await
        .unwrap();
    assert_eq!(result, LiveResult::default());
}

// go: internal/handlers/media/gemini_live_stt_test.go::TestTranscribeGeminiLive_EmptyAudio
#[tokio::test]
async fn empty_audio_is_a_400() {
    let error = transcribe_live_socket(
        "https://host/v1beta/models",
        "m",
        "k",
        &[],
        "audio/wav",
        &no_form(),
    )
    .await
    .unwrap_err();
    assert_eq!(error.status, StatusCode::BAD_REQUEST);
}

// go: internal/handlers/media/gemini_live_stt_test.go::TestTranscribeGeminiLive_InvalidPCMLength
#[tokio::test]
async fn odd_length_raw_pcm_is_a_400() {
    let error = transcribe_live_socket(
        "https://host/v1beta/models",
        "m",
        "k",
        &[1],
        PCM_MIME,
        &no_form(),
    )
    .await
    .unwrap_err();
    assert_eq!(error.status, StatusCode::BAD_REQUEST);
}

// go: internal/handlers/media/gemini_live_stt_test.go::TestLiveSystemInstruction
#[test]
fn system_instruction_precedence() {
    let form = |pairs: &[(&str, &str)]| {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect::<BTreeMap<_, _>>()
    };
    assert_eq!(
        live_system_instruction(&no_form()),
        "Transcribe the spoken audio verbatim."
    );
    assert_eq!(
        live_system_instruction(&form(&[("prompt", "spell it out")])),
        "spell it out"
    );
    assert_eq!(
        live_system_instruction(&form(&[("prompt", "spell it out"), ("language", "de")])),
        "spell it out Language: de."
    );
    assert_eq!(
        live_system_instruction(&form(&[
            ("system_instruction", "only numbers"),
            ("prompt", "ignored"),
            ("language", "ignored"),
        ])),
        "only numbers"
    );
}

// go: internal/handlers/media/gemini_live_stt_test.go::TestLiveTimeoutFieldClampsAtMax
#[test]
fn timeout_field_clamps_at_the_ceiling() {
    let form = BTreeMap::from([
        ("setup_timeout_ms".to_owned(), "999999999".to_owned()),
        ("turn_timeout_ms".to_owned(), "not-a-number".to_owned()),
    ]);
    assert_eq!(
        live_timeout(&form, "setup_timeout_ms", Duration::from_secs(1)),
        Duration::from_secs(300)
    );
    let fallback = Duration::from_secs(7);
    assert_eq!(live_timeout(&form, "turn_timeout_ms", fallback), fallback);
    assert_eq!(
        live_timeout(&no_form(), "turn_timeout_ms", fallback),
        fallback
    );
}

// go: internal/handlers/media/gemini_native_test.go::TestHandleGeminiSTT_NativeLane
#[tokio::test]
async fn rest_lane_dials_the_native_route_with_the_api_key_header() {
    type Seen = Arc<Mutex<Option<(String, HeaderMap)>>>;
    let seen: Seen = Arc::default();
    let address = serve(
        Router::new()
            .fallback(post(
                |State(seen): State<Seen>,
                 uri: axum::http::Uri,
                 headers: HeaderMap,
                 _body: Bytes| async move {
                    *seen.lock().unwrap() = Some((uri.path().to_owned(), headers));
                    r#"{"candidates":[{"content":{"parts":[{"text":"hello transcript"}]}}]}"#
                },
            ))
            .with_state(seen.clone()),
    )
    .await;
    let (_dir, state) = state();
    seed_connection(
        &state,
        "conn-gm-stt",
        "gemini",
        "apikey",
        1,
        json!({"apiKey": "key-stt", "baseUrl": format!("http://{address}")}),
    );
    let (content_type, body) = multipart(&[
        ("model", None, b"gemini/gemini-2.5-flash"),
        ("response_format", None, b"json"),
        ("file", Some("speech.wav"), b"fakewavbytes"),
    ]);
    let response = transcribe_rest(&state, &body, &content_type, "gemini-2.5-flash", None)
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    assert!(String::from_utf8_lossy(&body).contains("hello transcript"));
    let (path, headers) = seen.lock().unwrap().clone().unwrap();
    assert_eq!(path, "/v1beta/models/gemini-2.5-flash:generateContent");
    assert_eq!(headers["x-goog-api-key"], "key-stt");
}
