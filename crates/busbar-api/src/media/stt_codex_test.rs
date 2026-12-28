use std::sync::{Arc, Mutex};

use axum::{
    Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::Response,
    routing::post,
};
use serde_json::json;

use super::{
    CodexForm, Env, FAILED, INVALID_RESPONSE, MAX_RESPONSE, MAX_TEXT, parse_form, read_response,
    transcribe, validate_form,
};
use crate::ApiState;
use crate::media::{
    stt::{MAX_AUDIO_BYTES, SttError, build_wav},
    test_support::{multipart, seed_connection, serve, state},
};

// go: internal/handlers/media/codex_stt_test.go::TestBuildWav
#[test]
fn wav_header_wraps_pcm_samples() {
    let pcm = [1u8, 2, 3, 4];
    let wav = build_wav(&pcm);
    assert_eq!(&wav[0..4], b"RIFF");
    assert_eq!(&wav[8..16], b"WAVEfmt ");
    assert_eq!(&wav[36..40], b"data");
    assert_eq!(
        u32::from_le_bytes(wav[4..8].try_into().unwrap()),
        wav.len() as u32 - 8
    );
    assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 24000);
    assert_eq!(
        u32::from_le_bytes(wav[40..44].try_into().unwrap()),
        pcm.len() as u32
    );
    assert_eq!(&wav[44..], &pcm);
}

// go: internal/handlers/media/codex_stt_test.go::TestParseCodexSTTForm
#[tokio::test]
async fn form_parser_defaults_and_refuses_unknown_or_duplicate_fields() {
    let file: &[u8] = &[1, 2, 3];
    type Part<'a> = (&'a str, Option<&'a str>, &'a [u8]);
    let cases: [(&str, Vec<Part>, Result<&str, &str>); 5] = [
        (
            "minimal body defaults to json",
            vec![("file", Some("a.wav"), file)],
            Ok("json"),
        ),
        (
            "response_format text is kept",
            vec![
                ("file", Some("a.wav"), file),
                ("response_format", None, b"text"),
            ],
            Ok("text"),
        ),
        (
            "empty language is tolerated",
            vec![("file", Some("a.wav"), file), ("language", None, b"")],
            Ok("json"),
        ),
        (
            "unknown field is refused",
            vec![("file", Some("a.wav"), file), ("boost", None, b"2")],
            Err("Unsupported or duplicate form field"),
        ),
        (
            "duplicate file is refused",
            vec![("file", Some("a.wav"), file), ("file", Some("a.wav"), file)],
            Err("Unsupported or duplicate form field"),
        ),
    ];
    for (name, parts, want) in cases {
        let (content_type, body) = multipart(&parts);
        match (parse_form(&body, &content_type).await, want) {
            (Ok(form), Ok(format)) => assert_eq!(form.response_format, format, "{name}"),
            (Err(error), Err(message)) => assert_eq!(error.message, message, "{name}"),
            (other, want) => panic!("{name}: got {other:?}, want {want:?}"),
        }
    }
    assert!(parse_form(&[], "application/json").await.is_err());
}

// go: internal/handlers/media/codex_stt_test.go::TestValidateCodexSTTForm
#[test]
fn form_validation_applies_the_parameter_contract() {
    let form = |format: &str, extra: Option<(&str, &str)>, file: Vec<u8>| CodexForm {
        response_format: format.into(),
        extras: extra
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
            .into_iter()
            .collect(),
        file,
    };
    let cases = [
        ("valid json", form("json", None, vec![1]), None),
        ("valid text", form("text", None, vec![1]), None),
        (
            "unsupported format",
            form("verbose_json", None, vec![1]),
            Some("Only json and text response formats are supported"),
        ),
        (
            "language is unsupported",
            form("json", Some(("language", "eng")), vec![1]),
            Some("language is not supported by Codex transcription"),
        ),
        (
            "prompt is unsupported",
            form("json", Some(("prompt", "hello")), vec![1]),
            Some("prompt is not supported by Codex transcription"),
        ),
        (
            "temperature is unsupported",
            form("json", Some(("temperature", "0.5")), vec![1]),
            Some("temperature is not supported by Codex transcription"),
        ),
        (
            "empty file",
            form("json", None, vec![]),
            Some("A non-empty audio file is required"),
        ),
        (
            "oversized file",
            form("json", None, vec![0; MAX_AUDIO_BYTES + 1]),
            Some("Audio exceeds 25 MiB"),
        ),
    ];
    for (name, form, want) in cases {
        match (validate_form(&form), want) {
            (Ok(()), None) => {}
            (Err(error), Some(message)) => assert_eq!(error.message, message, "{name}"),
            (other, want) => panic!("{name}: got {other:?}, want {want:?}"),
        }
    }
}

// go: internal/handlers/media/codex_stt_test.go::TestReadCodexSTTResponse
#[test]
fn upstream_answer_is_bounded_and_validated() {
    assert_eq!(
        read_response(br#"{"text":"hello there"}"#).unwrap(),
        "hello there"
    );
    for body in [
        b"not json".to_vec(),
        br#"{"segments":[]}"#.to_vec(),
        format!(r#"{{"text":"{}"}}"#, "a".repeat(MAX_TEXT + 1)).into_bytes(),
    ] {
        assert_eq!(read_response(&body).unwrap_err().message, INVALID_RESPONSE);
    }
    assert!(read_response(&vec![b'a'; MAX_RESPONSE + 10]).is_err());
}

fn canned_wav() -> Env {
    Env {
        upstream: String::new(),
        convert: |_| Box::pin(async { Ok(build_wav(&[1, 2, 3, 4])) }),
    }
}

async fn run(
    state: &ApiState,
    upstream: &str,
    extra: &[(&str, &str)],
    env: Option<Env>,
) -> Result<(StatusCode, String, HeaderMap), SttError> {
    let mut parts: Vec<(&str, Option<&str>, &[u8])> = vec![("file", Some("a.mp3"), &[9, 9, 9])];
    parts.extend(
        extra
            .iter()
            .map(|(key, value)| (*key, None, value.as_bytes())),
    );
    let (content_type, body) = multipart(&parts);
    let mut env = env.unwrap_or_else(canned_wav);
    env.upstream = upstream.to_owned();
    let response: Response = transcribe(state, &body, &content_type, None, &env).await?;
    let (parts, body) = response.into_parts();
    let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    Ok((
        parts.status,
        String::from_utf8(bytes.to_vec()).unwrap(),
        parts.headers,
    ))
}

fn seed_codex(state: &ApiState, account: bool) {
    let mut data = json!({"apiKey": "eyJtest-access-token"});
    if account {
        data["providerSpecificData"] = json!({"chatgptAccountId": "acc-test-123"});
    }
    seed_connection(state, "conn-cx-stt", "codex", "oauth", 1, data);
}

type Seen = Arc<Mutex<Option<(HeaderMap, Vec<u8>)>>>;

async fn upstream(status: StatusCode, body: &'static str) -> (String, Seen) {
    let seen: Seen = Arc::default();
    let address = serve(
        Router::new()
            .route(
                "/",
                post(
                    move |State(seen): State<Seen>, headers: HeaderMap, bytes: Bytes| async move {
                        *seen.lock().unwrap() = Some((headers, bytes.to_vec()));
                        (status, body)
                    },
                ),
            )
            .with_state(seen.clone()),
    )
    .await;
    (format!("http://{address}/"), seen)
}

// go: internal/handlers/media/codex_stt_test.go::TestHandleCodexSTTUpstreamContract
#[tokio::test]
async fn upstream_receives_the_codex_identity_and_a_wav_part() {
    let (url, seen) = upstream(StatusCode::OK, r#"{"text":"hello from codex"}"#).await;
    let (_dir, state) = state();
    seed_codex(&state, true);
    let (status, body, _) = run(&state, &url, &[], None).await.unwrap();
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, r#"{"text":"hello from codex"}"#);
    let (headers, sent) = seen.lock().unwrap().clone().unwrap();
    assert_eq!(headers["authorization"], "Bearer eyJtest-access-token");
    assert_eq!(headers["chatgpt-account-id"], "acc-test-123");
    assert_eq!(headers["user-agent"], "codex_cli_rs/0.180.0");
    assert!(
        headers["content-type"]
            .to_str()
            .unwrap()
            .contains("multipart/form-data")
    );
    let sent = String::from_utf8_lossy(&sent).into_owned();
    assert!(sent.contains("RIFF") && sent.contains("filename=\"audio.wav\""));
}

// go: internal/handlers/media/codex_stt_test.go::TestHandleCodexSTTFormatsAndErrors
#[tokio::test]
async fn formats_and_error_statuses() {
    // text response format answers plain text
    let (url, _) = upstream(StatusCode::OK, r#"{"text":"plain answer"}"#).await;
    let (_dir, state) = state();
    seed_codex(&state, true);
    let (status, body, headers) = run(&state, &url, &[("response_format", "text")], None)
        .await
        .unwrap();
    assert_eq!((status, body.as_str()), (StatusCode::OK, "plain answer"));
    assert!(
        headers["content-type"]
            .to_str()
            .unwrap()
            .contains("text/plain")
    );

    // an upstream 400 stops before the fallback
    let (url, _) = upstream(StatusCode::BAD_REQUEST, "").await;
    let error = run(&state, &url, &[], None).await.unwrap_err();
    assert_eq!(
        (error.status, error.message.as_str()),
        (StatusCode::BAD_REQUEST, FAILED)
    );

    // an unusable answer is a 502
    let (url, _) = upstream(StatusCode::OK, r#"{"no_text_here":true}"#).await;
    let error = run(&state, &url, &[], None).await.unwrap_err();
    assert_eq!(
        (error.status, error.message.as_str()),
        (StatusCode::BAD_GATEWAY, INVALID_RESPONSE)
    );

    // missing OAuth account data is a 401 without reaching upstream
    let (url, seen) = upstream(StatusCode::OK, r#"{"text":"x"}"#).await;
    let (_dir, state) = crate::media::test_support::state();
    seed_codex(&state, false);
    let error = run(&state, &url, &[], None).await.unwrap_err();
    assert_eq!(
        (error.status, error.message.as_str()),
        (
            StatusCode::UNAUTHORIZED,
            "A valid Codex OAuth account is required"
        )
    );
    assert!(
        seen.lock().unwrap().is_none(),
        "upstream must not be reached"
    );
}

// go: internal/handlers/media/codex_stt_test.go::TestHandleCodexSTTRealConversion
#[tokio::test]
async fn real_ffmpeg_conversion_uploads_a_wav() {
    if std::process::Command::new("ffmpeg")
        .arg("-version")
        .output()
        .is_err()
    {
        return;
    }
    let (url, seen) = upstream(StatusCode::OK, r#"{"text":"converted"}"#).await;
    let (_dir, state) = state();
    seed_codex(&state, true);
    let wav = build_wav(&vec![0u8; 24000 / 4 * 2]);
    let (content_type, body) = multipart(&[("file", Some("a.wav"), &wav)]);
    let env = Env {
        upstream: url,
        ..Env::production()
    };
    let response = transcribe(&state, &body, &content_type, None, &env)
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let (_, sent) = seen.lock().unwrap().clone().unwrap();
    assert!(String::from_utf8_lossy(&sent).contains("RIFF"));
}
