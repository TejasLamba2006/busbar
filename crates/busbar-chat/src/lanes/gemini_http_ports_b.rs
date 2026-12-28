//! Post-commit stream failures on the native Gemini lane (Go `gemini_v1beta_test.go`).

use super::*;
use bytes::Bytes;

const CONTENT: &str = "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"model\":\"some-model\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"}}]}\n\n";

async fn relay(chunks: Vec<Result<Bytes, std::io::Error>>) -> String {
    let response = Response::new(Body::from_stream(futures::stream::iter(chunks)));
    let response =
        translate_gemini_stream(response, "some-model".into(), Duration::from_secs(60)).await;
    let bytes = to_bytes(response.into_body(), 1 << 20)
        .await
        .expect("relayed stream");
    String::from_utf8(bytes.to_vec()).expect("UTF-8")
}

// go: internal/handlers/chat/gemini_v1beta_test.go::TestGeminiStreamWriter_PostCommitErrorIsAPIErrorEnvelope
#[tokio::test]
async fn post_commit_error_is_one_api_error_envelope() {
    let body = relay(vec![
        Ok(Bytes::from(CONTENT)),
        Err(std::io::Error::other("upstream connection lost")),
    ])
    .await;
    assert!(
        !body.contains("event: error") && !body.contains("[DONE]"),
        "Gemini lane must not emit OpenAI framing: {body:?}"
    );
    assert!(body.contains("hi"), "content before the failure must survive: {body:?}");
    let frames: Vec<&str> = body.trim().split("\n\n").collect();
    let last = frames.last().expect("a terminal frame");
    let envelope: Value = serde_json::from_str(last)
        .unwrap_or_else(|error| panic!("terminal frame is not one JSON envelope: {last:?} ({error})"));
    assert_eq!(envelope["error"]["code"], 502);
    assert_eq!(envelope["error"]["status"], "UNAVAILABLE");
    assert!(
        envelope["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("upstream connection lost")),
        "{envelope}"
    );
}

// go: internal/handlers/chat/gemini_v1beta_test.go::TestGeminiStreamWriter_TerminalErrorDropsTrailingContent
#[tokio::test]
async fn terminal_error_drops_trailing_content() {
    // One write: the error event, then a further content event after it.
    let tail = concat!(
        "data: {\"error\":{\"message\":\"upstream died\",\"type\":\"server_error\",\"code\":\"upstream_error\"}}\n\n",
        "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"model\":\"some-model\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"AFTER-THE-END\"}}]}\n\n"
    );
    let body = relay(vec![Ok(Bytes::from(CONTENT)), Ok(Bytes::from(tail))]).await;
    assert!(
        !body.contains("AFTER-THE-END"),
        "content after the terminal error reached the client: {body:?}"
    );
    assert_eq!(
        body.matches("\"error\"").count(),
        1,
        "error frame count, want exactly 1: {body:?}"
    );
    assert!(
        !body.contains("[DONE]") && !body.contains("event: error"),
        "Gemini lane must not emit OpenAI framing: {body:?}"
    );
}
