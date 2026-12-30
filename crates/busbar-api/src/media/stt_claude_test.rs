use std::sync::{Arc, Mutex};

use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_tungstenite::{
    accept_hdr_async,
    tungstenite::{
        Message,
        handshake::server::{ErrorResponse, Request, Response as Handshake},
        protocol::{CloseFrame, frame::coding::CloseCode},
    },
};

use super::{Env, SttError, keyterms, transcribe, voice_language};
use crate::ApiState;
use crate::media::test_support::{multipart, seed_connection, state};

const PCM: usize = 70_000;

#[derive(Default)]
struct Seen {
    uri: String,
    headers: Vec<(String, String)>,
    audio: usize,
    controls: Vec<String>,
}

/// Stands in for Anthropic: refuses the first `refusals` handshakes with `status`, then answers
/// each stream with `frames` once the client has sent everything.
async fn voice_server(refusals: usize, status: u16, frames: Vec<Value>, close: CloseCode) -> (Env, Arc<Mutex<Vec<Seen>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream = format!("ws://{}/voice_stream", listener.local_addr().unwrap());
    let log: Arc<Mutex<Vec<Seen>>> = Arc::default();
    let seen = log.clone();
    tokio::spawn(async move {
        let mut call = 0;
        while let Ok((stream, _)) = listener.accept().await {
            call += 1;
            let mut entry = Seen::default();
            #[allow(clippy::result_large_err, reason = "the signature is tungstenite's")]
            let handshake = |request: &Request, answer: Handshake| {
                entry.uri = request.uri().to_string();
                entry.headers = request
                    .headers()
                    .iter()
                    .map(|(name, value)| (name.to_string(), value.to_str().unwrap_or_default().to_owned()))
                    .collect();
                if call > refusals {
                    return Ok(answer);
                }
                let mut refusal = ErrorResponse::new(None);
                *refusal.status_mut() = status.try_into().unwrap();
                Err(refusal)
            };
            let socket = accept_hdr_async(stream, handshake).await;
            if let Ok(mut socket) = socket {
                while let Some(Ok(message)) = socket.next().await {
                    match message {
                        Message::Binary(bytes) => entry.audio += bytes.len(),
                        Message::Text(text) => {
                            entry.controls.push(text.to_string());
                            if text.contains("CloseStream") {
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                for frame in &frames {
                    let _ = socket.send(Message::text(frame.to_string())).await;
                }
                let _ = socket.close(Some(CloseFrame { code: close, reason: "".into() })).await;
            }
            seen.lock().unwrap().push(entry);
        }
    });
    let decode: super::Convert = |_| Box::pin(async { Ok(vec![0; PCM]) });
    (Env { upstream, decode }, log)
}

fn account(state: &ApiState, id: &str, priority: i64, data: Value) {
    seed_connection(state, id, "claude", "oauth", priority, data);
}

async fn ask(state: &ApiState, env: &Env, fields: &[(&str, &str)]) -> Result<String, SttError> {
    let mut parts: Vec<(&str, Option<&str>, &[u8])> = vec![("model", None, b"cc/transcribe"), ("file", Some("a.wav"), b"audio")];
    parts.extend(fields.iter().map(|(name, value)| (*name, None, value.as_bytes())));
    let (content_type, body) = multipart(&parts);
    let answer = transcribe(state, &body, &content_type, None, env).await?;
    let bytes = axum::body::to_bytes(answer.into_body(), 1 << 20).await.unwrap();
    Ok(String::from_utf8(bytes.to_vec()).unwrap())
}

fn two_utterances() -> Vec<Value> {
    vec![
        json!({"type": "TranscriptText", "data": "Hello"}),
        json!({"type": "TranscriptText", "data": "Hello world."}),
        json!({"type": "TranscriptEndpoint"}),
        json!({"type": "TranscriptInterim", "data": "Testing Busbar"}),
    ]
}

#[tokio::test]
async fn audio_goes_out_as_claude_code_and_comes_back_in_every_format() {
    let (_dir, state) = state();
    // An address stored on the account must never receive its token.
    account(&state, "c1", 1, json!({"accessToken": "token-1", "providerSpecificData": {"baseUrl": "ws://127.0.0.1:1"}}));
    let (env, log) = voice_server(0, 0, two_utterances(), CloseCode::Normal).await;

    let json = ask(&state, &env, &[("language", "Hindi"), ("prompt", "Busbar, Tejas")]).await.unwrap();
    assert_eq!(serde_json::from_str::<Value>(&json).unwrap(), json!({"text": "Hello world. Testing Busbar"}));
    let text = ask(&state, &env, &[("response_format", "text")]).await.unwrap();
    assert_eq!(text, "Hello world. Testing Busbar");
    let verbose = ask(&state, &env, &[("response_format", "verbose_json")]).await.unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&verbose).unwrap(),
        json!({"text": "Hello world. Testing Busbar",
            "segments": [{"id": 0, "text": "Hello world."}, {"id": 1, "text": "Testing Busbar"}]})
    );

    let log = log.lock().unwrap();
    let first = &log[0];
    assert_eq!(first.audio, PCM);
    assert!(first.controls[0].contains("KeepAlive") && first.controls[1].contains("CloseStream"));
    for part in ["encoding=linear16", "sample_rate=16000", "language=hi"] {
        assert!(first.uri.contains(part), "{part} in {}", first.uri);
    }
    let header = |name: &str| first.headers.iter().find(|(known, _)| known == name).map_or("", |(_, value)| value);
    assert_eq!(header("authorization"), "Bearer token-1");
    assert_eq!(header("x-app"), "cli");
    assert_eq!(header("x-config-keyterms"), "Busbar,Tejas");
    assert!(header("user-agent").starts_with("claude-cli/"));
}

#[tokio::test]
async fn a_refused_account_hands_over_to_the_next() {
    let (_dir, state) = state();
    account(&state, "c1", 1, json!({"accessToken": "token-1"}));
    account(&state, "c2", 2, json!({"accessToken": "token-2"}));
    let (env, log) = voice_server(1, 429, two_utterances(), CloseCode::Normal).await;
    assert!(ask(&state, &env, &[]).await.unwrap().contains("Hello world."));
    assert_eq!(log.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn a_broken_stream_keeps_its_words_and_an_empty_one_is_an_error() {
    let (_dir, state) = state();
    account(&state, "c1", 1, json!({"accessToken": "token-1"}));
    let (env, _) = voice_server(0, 0, two_utterances(), CloseCode::Error).await;
    assert!(ask(&state, &env, &[]).await.unwrap().contains("Testing Busbar"));

    let failure = vec![json!({"type": "TranscriptError", "description": "no speech engine"})];
    let (env, _) = voice_server(0, 0, failure, CloseCode::Normal).await;
    let error = ask(&state, &env, &[]).await.unwrap_err();
    assert_eq!(error.status, 502);
    assert!(error.message.contains("no speech engine"), "{error}");
}

#[tokio::test]
async fn bad_requests_and_accounts_without_a_sign_in_never_reach_anthropic() {
    let (_dir, state) = state();
    account(&state, "c1", 1, json!({"apiKey": "sk-ant-api03-test"}));
    let (env, log) = voice_server(0, 0, two_utterances(), CloseCode::Normal).await;
    assert_eq!(ask(&state, &env, &[("response_format", "srt")]).await.unwrap_err().status, 400);
    assert_eq!(ask(&state, &env, &[("boost", "2")]).await.unwrap_err().status, 400);
    assert_eq!(ask(&state, &env, &[]).await.unwrap_err().status, 401);
    assert!(log.lock().unwrap().is_empty());
}

#[test]
fn languages_and_keyterms_follow_claude_code() {
    for (raw, code) in [("", "en"), ("auto", "en"), ("hi", "hi"), ("pt-BR", "pt"), ("Deutsch", "de"), ("हिंदी", "hi"), ("tlh", "en")] {
        assert_eq!(voice_language(raw), code, "{raw}");
    }
    assert_eq!(keyterms("Busbar, OpenWhispr\nClaude  Code,  Tejas  , Busbar, हिंदी"), "Busbar,OpenWhispr,Claude Code,Tejas");
    assert_eq!(keyterms(&format!("ok,{}", "x".repeat(1022))), "ok");
}
