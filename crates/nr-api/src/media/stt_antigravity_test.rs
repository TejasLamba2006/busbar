use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use axum::{
    Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::post,
};
use serde_json::{Value, json};

use super::transcribe;
use crate::ApiState;
use crate::media::{
    stt::{ANTIGRAVITY_USER_AGENT, ANTIGRAVITY_VERSION, SttError},
    test_support::{multipart, seed_connection, serve, state},
};

const OK_STT: &str =
    r#"{"response":{"candidates":[{"content":{"parts":[{"text":"transcribed"}]}}]}}"#;

async fn ask(state: &ApiState) -> Result<(StatusCode, String), SttError> {
    let (content_type, body) = multipart(&[
        ("file", Some("test.mp3"), b"dummy mp3 audio content"),
        ("model", None, b"antigravity/gemini-2.5-flash"),
        ("response_format", None, b"json"),
    ]);
    let response = transcribe(state, &body, &content_type, "gemini-2.5-flash", None).await?;
    let (parts, body) = response.into_parts();
    let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    Ok((parts.status, String::from_utf8(bytes.to_vec()).unwrap()))
}

// go: internal/handlers/media/antigravity_stt_test.go::TestHandleSTT_Antigravity
#[tokio::test]
async fn transcribes_through_the_cloud_code_wrapper() {
    type Seen = Arc<std::sync::Mutex<Option<(String, HeaderMap, Value)>>>;
    let seen: Seen = Arc::default();
    let address = serve(
        Router::new()
            .route(
                "/v1internal:generateContent",
                post(
                    |State(seen): State<Seen>,
                     headers: HeaderMap,
                     body: axum::Json<Value>| async move {
                        *seen.lock().unwrap() = Some(("ok".into(), headers, body.0));
                        OK_STT.replace("transcribed", "Hello, this is a test audio transcription.")
                    },
                ),
            )
            .with_state(seen.clone()),
    )
    .await;
    let (_dir, state) = state();
    seed_connection(
        &state,
        "conn-ag-stt",
        "antigravity",
        "oauth",
        1,
        json!({"apiKey": "ag-token-stt-123", "projectId": "test-stt-proj", "baseUrl": format!("http://{address}")}),
    );
    let (status, body) = ask(&state).await.unwrap();
    assert_eq!(status, StatusCode::OK);
    let parsed: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed["text"], "Hello, this is a test audio transcription.");
    let (_, headers, sent) = seen.lock().unwrap().clone().unwrap();
    assert_eq!(headers["authorization"], "Bearer ag-token-stt-123");
    assert_eq!(headers["x-client-version"], ANTIGRAVITY_VERSION);
    assert_eq!(headers["user-agent"], ANTIGRAVITY_USER_AGENT);
    assert_eq!(sent["project"], "test-stt-proj");
    let part = &sent["request"]["contents"][0]["parts"][1]["inlineData"];
    assert_eq!(part["mimeType"], "audio/mpeg");
}

#[derive(Clone, Default)]
struct Hits {
    first: Arc<AtomicUsize>,
    second: Arc<AtomicUsize>,
}

async fn two_accounts(
    first_status: StatusCode,
    first_body: &'static str,
) -> (ApiState, Hits, tempfile::TempDir) {
    let hits = Hits::default();
    let address = serve(
        Router::new()
            .route(
                "/v1internal:generateContent",
                post(
                    move |State(hits): State<Hits>, headers: HeaderMap| async move {
                        match headers["authorization"].to_str().unwrap() {
                            "Bearer ag-tok-conn-ag-stt-1" => {
                                hits.first.fetch_add(1, Ordering::SeqCst);
                                (
                                    StatusCode::from_u16(first_status.as_u16()).unwrap(),
                                    first_body,
                                )
                            }
                            _ => {
                                hits.second.fetch_add(1, Ordering::SeqCst);
                                (StatusCode::OK, OK_STT)
                            }
                        }
                    },
                ),
            )
            .with_state(hits.clone()),
    )
    .await;
    let (dir, state) = state();
    for (index, id) in ["conn-ag-stt-1", "conn-ag-stt-2"].into_iter().enumerate() {
        seed_connection(
            &state,
            id,
            "antigravity",
            "oauth",
            index as i64 + 1,
            json!({"apiKey": format!("ag-tok-{id}"), "projectId": "test-stt-proj", "baseUrl": format!("http://{address}")}),
        );
    }
    (state, hits, dir)
}

// go: internal/handlers/media/antigravity_stt_test.go::TestHandleSTT_AntigravityStopsOnNonRetryable400AndRotatesOn429
#[tokio::test]
async fn stops_on_non_retryable_400_and_rotates_on_429() {
    let (state, hits, _dir) = two_accounts(
        StatusCode::BAD_REQUEST,
        r#"{"error":{"code":400,"message":"unsupported audio"}}"#,
    )
    .await;
    assert!(ask(&state).await.is_err());
    assert_eq!(
        (
            hits.first.load(Ordering::SeqCst),
            hits.second.load(Ordering::SeqCst)
        ),
        (1, 0)
    );

    let (state, hits, _dir) = two_accounts(
        StatusCode::TOO_MANY_REQUESTS,
        r#"{"error":{"code":429,"message":"quota exceeded"}}"#,
    )
    .await;
    let (status, _) = ask(&state).await.unwrap();
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        (
            hits.first.load(Ordering::SeqCst),
            hits.second.load(Ordering::SeqCst)
        ),
        (1, 1)
    );
}
