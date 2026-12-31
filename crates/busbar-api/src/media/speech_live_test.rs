use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{extract::Request, middleware::Next};
use busbar_auth::AuthenticatedApiKey;
use busbar_db::repo::CreateApiKeyParams;
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, accept_hdr_async, connect_async,
    tungstenite::{
        Error, Message,
        handshake::server::{ErrorResponse, Request as Handshake, Response as Accepted},
        protocol::{CloseFrame, frame::coding::CloseCode},
    },
};

use crate::{
    ApiState,
    media::test_support::{seed_connection, serve, state},
};

#[derive(Default)]
struct Seen {
    /// Path with query of each handshake, and its headers.
    handshakes: Vec<(String, Vec<(String, String)>)>,
    texts: Vec<String>,
    binaries: Vec<Vec<u8>>,
    closes: Vec<u16>,
}

type Log = Arc<Mutex<Seen>>;

/// Echoes every frame. A key containing `refuse` is turned away at the handshake; the message
/// `{"bye":true}` makes it close with 4008 and a reason that names the key.
async fn provider() -> (SocketAddr, Log) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let log = Log::default();
    let record = log.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(connection(stream, record.clone()));
        }
    });
    (address, log)
}

#[allow(clippy::result_large_err)]
async fn connection(stream: TcpStream, log: Log) {
    let mut key = String::new();
    let callback = |request: &Handshake, response: Accepted| {
        let headers: Vec<(String, String)> = request
            .headers()
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_str().unwrap_or_default().to_owned()))
            .collect();
        key = headers
            .iter()
            .find(|(name, _)| matches!(name.as_str(), "authorization" | "xi-api-key" | "api-subscription-key"))
            .map(|(_, value)| value.clone())
            .unwrap_or_default();
        log.lock().unwrap().handshakes.push((request.uri().to_string(), headers));
        if key.contains("refuse") {
            let mut refusal = ErrorResponse::new(Some(format!("slow down, {key}")));
            *refusal.status_mut() = tokio_tungstenite::tungstenite::http::StatusCode::TOO_MANY_REQUESTS;
            return Err(refusal);
        }
        Ok(response)
    };
    let Ok(mut socket) = accept_hdr_async(stream, callback).await else {
        return;
    };
    while let Some(Ok(message)) = socket.next().await {
        match message {
            Message::Text(text) if text.contains("\"bye\"") => {
                let reason = format!("quota of {key}").into();
                let _ = socket.close(Some(CloseFrame { code: CloseCode::from(4008), reason })).await;
            }
            Message::Text(text) => {
                log.lock().unwrap().texts.push(text.as_str().to_owned());
                let _ = socket.send(Message::Text(text)).await;
            }
            Message::Binary(bytes) => {
                log.lock().unwrap().binaries.push(bytes.to_vec());
                let _ = socket.send(Message::Binary(bytes)).await;
            }
            Message::Close(frame) => {
                log.lock().unwrap().closes.push(frame.map_or(1005, |frame| frame.code.into()));
            }
            _ => {}
        }
    }
}

/// The live routes as a key would reach them.
async fn gateway(state: &ApiState, allowed: &[&str]) -> SocketAddr {
    let id = format!("key-{}", uuid::Uuid::new_v4());
    state
        .repo
        .create_api_key(CreateApiKeyParams {
            id: id.clone(),
            key: format!("sk-busbar-{id}"),
            name: Some(id.clone()),
            machine_id: None,
            key_display: None,
            token_quota: 0,
            context_limit: 0,
        })
        .unwrap();
    if !allowed.is_empty() {
        let allowed: Vec<String> = allowed.iter().map(|model| (*model).to_owned()).collect();
        state.repo.set_allowed_models(&id, &allowed).unwrap();
    }
    let key = state.repo.get_api_key_by_id(&id).unwrap().unwrap();
    let app = super::routes()
        .layer(axum::middleware::from_fn(move |mut request: Request, next: Next| {
            request.extensions_mut().insert(AuthenticatedApiKey(key.clone()));
            next.run(request)
        }))
        .with_state(state.clone());
    serve(app).await
}

fn account(state: &ApiState, id: &str, provider: &str, priority: i64, key: &str, upstream: SocketAddr, extra: Value) {
    let mut data = json!({"apiKey": key, "baseUrl": format!("http://{upstream}")});
    data.as_object_mut().unwrap().extend(extra.as_object().cloned().unwrap_or_default());
    seed_connection(state, id, provider, "apikey", priority, data);
}

type Client = WebSocketStream<MaybeTlsStream<TcpStream>>;

async fn open(gateway: SocketAddr, path: &str) -> Result<Client, (u16, String)> {
    match connect_async(format!("ws://{gateway}{path}")).await {
        Ok((client, _)) => Ok(client),
        Err(Error::Http(response)) => Err((
            response.status().as_u16(),
            String::from_utf8_lossy(response.body().as_deref().unwrap_or_default()).into_owned(),
        )),
        Err(error) => panic!("{error}"),
    }
}

async fn next(client: &mut Client) -> Message {
    tokio::time::timeout(Duration::from_secs(10), client.next())
        .await
        .expect("a frame")
        .expect("an open socket")
        .expect("a readable frame")
}

async fn close_of(client: &mut Client) -> (u16, String) {
    loop {
        if let Message::Close(frame) = next(client).await {
            return frame.map_or((1005, String::new()), |f| (f.code.into(), f.reason.as_str().to_owned()));
        }
    }
}

/// Sends a text and returns what came back.
async fn echo(client: &mut Client, text: &str) -> String {
    client.send(Message::Text(text.into())).await.unwrap();
    match next(client).await {
        Message::Text(text) => text.as_str().to_owned(),
        other => panic!("expected text, got {other:?}"),
    }
}

async fn statuses(state: &ApiState, count: usize) -> Vec<String> {
    for _ in 0..200 {
        assert!(state.chat.usage_writer.flush(Duration::from_secs(5)));
        let rows = state.repo.get_recent_usage_history(100).unwrap();
        if rows.len() >= count {
            // Long enough for a second row of the same stream to show up.
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert!(state.chat.usage_writer.flush(Duration::from_secs(5)));
            let rows = state.repo.get_recent_usage_history(100).unwrap();
            return rows.into_iter().map(|row| row.status).collect();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("no usage row");
}

#[tokio::test]
async fn every_table_row_relays_both_ways_with_the_account_key() {
    let (upstream, log) = provider().await;
    let (_dir, state) = state();
    for name in ["soniox", "smallest", "sarvam", "elevenlabs", "deepgram"] {
        account(&state, &format!("rows-{name}"), name, 1, &format!("up-{name}"), upstream, json!({}));
    }
    let gateway = gateway(&state, &[]).await;
    let tts = "/v1/audio/speech/stream";
    let stt = "/audio/transcriptions/stream";
    // path, model, client query, upstream path and query, header, value, first message, what arrives
    let rows = [
        (stt, "soniox/stt-rt-v6", "", "/transcribe-websocket", "authorization", "Bearer up-soniox",
            r#"{"audio_format":"auto"}"#, json!({"audio_format": "auto", "model": "stt-rt-v6"})),
        (tts, "soniox/tts-rt-v2", "", "/tts-websocket", "authorization", "Bearer up-soniox",
            r#"{"stream_id":"a","voice":"Adrian"}"#, json!({"stream_id": "a", "voice": "Adrian", "model": "tts-rt-v2"})),
        (stt, "smallest/pulse", "&language=en", "/waves/v1/stt/live?model=pulse&language=en", "authorization",
            "Bearer up-smallest", r#"{"type":"finalize"}"#, json!({"type": "finalize"})),
        (tts, "smallest/lightning_v3.1_pro", "", "/waves/v1/tts/live", "authorization", "Bearer up-smallest",
            r#"{"text":"hi","voice_id":"meher"}"#,
            json!({"text": "hi", "voice_id": "meher", "model": "lightning_v3.1_pro"})),
        (stt, "sarvam/saaras:v4", "&language_code=hi-IN", "/speech-to-text-realtime/ws?model=saaras%3Av4&language_code=hi-IN",
            "api-subscription-key", "up-sarvam", r#"{"event":"flush"}"#, json!({"event": "flush"})),
        (stt, "sarvam/saarika:v2.5", "&language-code=hi-IN", "/speech-to-text/ws?model=saarika%3Av2.5&language-code=hi-IN",
            "api-subscription-key", "up-sarvam", r#"{"type":"flush"}"#, json!({"type": "flush"})),
        (stt, "sarvam/dictate-v1", "", "/v2/dictate/ws?model=dictate-v1", "api-subscription-key", "up-sarvam",
            r#"{"event":"end"}"#, json!({"event": "end"})),
        (tts, "sarvam/bulbul:v3", "", "/text-to-speech/ws?model=bulbul%3Av3", "api-subscription-key", "up-sarvam",
            r#"{"type":"config","data":{"speaker":"shubh"}}"#,
            json!({"type": "config", "data": {"speaker": "shubh", "model": "bulbul:v3"}})),
        (stt, "elevenlabs/scribe_v2_realtime", "", "/v1/speech-to-text/realtime?model_id=scribe_v2_realtime",
            "xi-api-key", "up-elevenlabs", r#"{"message_type":"input_audio_chunk"}"#,
            json!({"message_type": "input_audio_chunk"})),
        (tts, "elevenlabs/eleven_flash_v2_5", "&voice=Vo1&output_format=pcm_16000",
            "/v1/text-to-speech/Vo1/stream-input?model_id=eleven_flash_v2_5&output_format=pcm_16000", "xi-api-key",
            "up-elevenlabs", r#"{"text":" "}"#, json!({"text": " "})),
        (tts, "elevenlabs/eleven_flash_v2_5", "&voice=Vo1&multi=true",
            "/v1/text-to-speech/Vo1/multi-stream-input?model_id=eleven_flash_v2_5", "xi-api-key", "up-elevenlabs",
            r#"{"text":" ","context_id":"a"}"#, json!({"text": " ", "context_id": "a"})),
        (tts, "elevenlabs/eleven_v4", "", "/v1/text-to-dialogue/stream-input?model_id=eleven_v4", "xi-api-key",
            "up-elevenlabs", r#"{"voices":["Vo1"]}"#, json!({"voices": ["Vo1"]})),
        (stt, "deepgram/nova-3", "&interim_results=true", "/v1/listen?model=nova-3&interim_results=true",
            "authorization", "Token up-deepgram", r#"{"type":"CloseStream"}"#, json!({"type": "CloseStream"})),
    ];
    for (index, (path, model, query, upstream_path, header, value, first, arrives)) in rows.into_iter().enumerate() {
        let mut client = open(gateway, &format!("{path}?model={model}{query}&key=sk-busbar-client"))
            .await
            .unwrap_or_else(|refusal| panic!("{model}: {refusal:?}"));
        let back: Value = serde_json::from_str(&echo(&mut client, first).await).unwrap();
        assert_eq!(back, arrives, "{model}");
        client.send(Message::Binary(vec![0, 159, 146, 150].into())).await.unwrap();
        // ElevenLabs, Soniox and the others take audio only on transcription.
        if path == stt {
            assert_eq!(next(&mut client).await, Message::Binary(vec![0, 159, 146, 150].into()), "{model}");
        } else {
            assert_eq!(close_of(&mut client).await.0, 1008, "{model}");
        }
        let seen = log.lock().unwrap();
        let (asked, headers) = &seen.handshakes[index];
        assert_eq!(asked, upstream_path, "{model}");
        assert!(headers.iter().any(|(name, sent)| name == header && sent == value), "{model}: {headers:?}");
        assert!(!format!("{asked}{headers:?}").contains("sk-busbar"), "{model}");
    }
}

#[tokio::test]
async fn the_checked_model_and_the_account_key_are_the_only_ones_upstream() {
    let (upstream, log) = provider().await;
    let (_dir, state) = state();
    account(&state, "rules-soniox", "soniox", 1, "up-secret", upstream, json!({}));
    let gateway = gateway(&state, &["soniox/tts-rt-v2"]).await;
    let path = "/v1/audio/speech/stream?model=soniox/tts-rt-v2&api_key=a&token=b&key=c&xi-api-key=d&authorization=e";
    let mut client = open(gateway, path).await.unwrap();
    for sent in [
        r#"{"stream_id":"a","model":"tts-expensive","api_key":"mine","Authorization":"x","key":"k","xi-api-key":"z","token":"t"}"#,
        r#"{"stream_id":"b","mod\u0065l":"tts-expensive","model":"tts-expensive","data":{"MODEL_ID":"other","key":"k"}}"#,
        r#"{"stream_id":"c","config":[{"modelId":"other","apiKey":"mine"}],"enable_reconnect":true}"#,
    ] {
        let back = echo(&mut client, sent).await;
        for banned in ["tts-expensive", "other", "mine", "\"k\"", "api_key", "apiKey", "uthorization", "token", "enable_reconnect"] {
            assert!(!back.contains(banned), "{banned} in {back}");
        }
        assert!(back.contains("tts-rt-v2"), "{back}");
    }
    // A JSON message dressed as a binary frame is checked the same way.
    client.send(Message::Binary(br#"{"model":"tts-expensive","stream_id":"d"}"#.to_vec().into())).await.unwrap();
    let Message::Binary(back) = next(&mut client).await else { panic!("binary") };
    assert_eq!(serde_json::from_slice::<Value>(&back).unwrap(), json!({"model": "tts-rt-v2", "stream_id": "d"}));
    client.send(Message::Text("".into())).await.unwrap();
    assert_eq!(next(&mut client).await, Message::Text("".into()));
    assert_eq!(log.lock().unwrap().handshakes[0].0, "/tts-websocket");

    for refused in ["not json {\"model\":\"x\"}", r#"["model"]"#, r#"{"type":"reconnect"}"#] {
        let mut client = open(gateway, "/v1/audio/speech/stream?model=soniox/tts-rt-v2").await.unwrap();
        client.send(Message::Text(refused.into())).await.unwrap();
        assert_eq!(close_of(&mut client).await.0, 1008, "{refused}");
    }
    let seen = log.lock().unwrap();
    assert_eq!(seen.texts.len(), 4, "{:?}", seen.texts);
}

#[tokio::test]
async fn a_stream_that_may_not_start_is_an_http_error() {
    let (upstream, log) = provider().await;
    let (_dir, state) = state();
    account(&state, "refuse-soniox", "soniox", 1, "up-secret", upstream, json!({}));
    let limited = gateway(&state, &["soniox/stt-rt-v6"]).await;
    let any = gateway(&state, &[]).await;
    let stt = "/v1/audio/transcriptions/stream";
    for (gateway, query, status, says) in [
        (any, "", 400, "missing model"),
        (any, "?model=soniox/stt-rt-v99", 400, "unknown stt model"),
        (any, "?model=soniox/stt-async-v6", 400, "no live endpoint for"),
        (any, "?model=openai/whisper-1", 400, "soniox, smallest, sarvam, elevenlabs, deepgram"),
        (any, "?model=soniox/stt-rt-v6&redirect=x", 400, "unsupported query parameter"),
        (any, "?model=sarvam/saaras:v4", 404, "no account"),
        (limited, "?model=smallest/pulse", 403, ""),
    ] {
        let Err((got, body)) = open(gateway, &format!("{stt}{query}")).await else {
            panic!("{query} was opened");
        };
        assert_eq!(got, status, "{query}: {body}");
        assert!(body.contains(says), "{query}: {body}");
        assert!(!body.contains("up-secret") && !body.contains("127.0.0.1"), "{body}");
    }
    assert!(log.lock().unwrap().handshakes.is_empty());
    // A request with no model names nothing to record.
    assert_eq!(statuses(&state, 6).await, vec!["error"; 6]);
}

#[tokio::test]
async fn a_refused_handshake_moves_to_the_next_account() {
    let (upstream, log) = provider().await;
    let (_dir, state) = state();
    account(&state, "over-a", "soniox", 1, "up-refuse-a", upstream, json!({}));
    account(&state, "over-b", "soniox", 2, "up-good-b", upstream, json!({}));
    let gateway = gateway(&state, &[]).await;
    let path = "/v1/audio/transcriptions/stream?model=soniox/stt-rt-v6";
    let mut client = open(gateway, path).await.unwrap();
    client.close(None).await.unwrap();
    assert_eq!(log.lock().unwrap().handshakes.len(), 2);
    assert!(state.repo.is_connection_model_locked("over-a", "stt-rt-v6").unwrap());

    state.repo.delete_provider_connection("over-b").unwrap();
    state.repo.unlock_connection_model("over-a", "stt-rt-v6").unwrap();
    let Err((status, body)) = open(gateway, path).await else { panic!("opened") };
    assert_eq!(status, 429, "{body}");
    assert!(body.contains("slow down"), "{body}");
    assert!(!body.contains("up-refuse-a") && !body.contains("127.0.0.1"), "{body}");
}

#[tokio::test]
async fn closes_travel_both_ways_without_the_account_key() {
    let (upstream, log) = provider().await;
    let (_dir, state) = state();
    account(&state, "close-soniox", "soniox", 1, "up-secret-key", upstream, json!({}));
    let gateway = gateway(&state, &[]).await;
    let path = "/v1/audio/transcriptions/stream?model=soniox/stt-rt-v6";

    let mut client = open(gateway, path).await.unwrap();
    client.send(Message::Text(r#"{"bye":true}"#.into())).await.unwrap();
    let (code, reason) = close_of(&mut client).await;
    assert_eq!(code, 4008);
    assert_eq!(reason, "quota of Bearer [redacted]");
    assert_eq!(statuses(&state, 1).await, ["error"]);

    let mut client = open(gateway, path).await.unwrap();
    let frame = CloseFrame { code: CloseCode::from(4001), reason: "done".into() };
    client.close(Some(frame)).await.unwrap();
    assert_eq!(close_of(&mut client).await.0, 4001);
    let rows = statuses(&state, 2).await;
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert!(rows.contains(&"success".to_owned()), "{rows:?}");
    assert!(log.lock().unwrap().closes.contains(&4001));
}

#[tokio::test]
async fn a_client_that_vanishes_frees_the_account_place() {
    let (upstream, _log) = provider().await;
    let (_dir, state) = state();
    account(&state, "place-soniox", "soniox", 1, "up-secret", upstream, json!({"maxConcurrent": 1}));
    let gateway = gateway(&state, &[]).await;
    let path = "/v1/audio/transcriptions/stream?model=soniox/stt-rt-v6";
    let first = open(gateway, path).await.unwrap();
    let Err((status, body)) = open(gateway, path).await else { panic!("opened over the limit") };
    assert_eq!(status, 429, "{body}");
    drop(first);
    let rows = statuses(&state, 2).await;
    assert_eq!(rows.len(), 2, "{rows:?}");
    let mut again = None;
    for _ in 0..200 {
        if let Ok(client) = open(gateway, path).await {
            again = Some(client);
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(again.is_some(), "the place of the vanished client was not freed");
}

#[test]
fn audio_that_looks_like_json_stays_audio() {
    use super::binary_message;
    assert_eq!(binary_message("stt", b"{\xff\x00"), Ok(None));
    assert_eq!(binary_message("stt", b"\x00\x01"), Ok(None));
    assert!(binary_message("stt", br#" {"model":"x"} "#).unwrap().is_some());
    assert!(binary_message("stt", br#"{"model":"x",}"#).is_err());
    assert!(binary_message("tts", b"\x00\x01").is_err());
}
