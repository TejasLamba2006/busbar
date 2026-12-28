//! OpenDesign Go (`opendesign-go.js`, `transports[]`): the endpoint follows the client's wire, Bearer on all three.
use busbar_core::ClientFormat;

use super::*;
use crate::go_tests::support::{Reply, mock};

const MODEL: &str = "deepseek-v4.1-flash";

fn reply(path: &str, stream: bool) -> Reply {
    let (body, sse) = match path {
        "/v1/responses" => (RESPONSES_JSON, RESPONSES_SSE),
        "/v1/messages" => (CLAUDE_JSON, CLAUDE_SSE),
        _ => (CHAT_JSON, CHAT_SSE),
    };
    if stream {
        Reply::new(200, sse).header("content-type", "text/event-stream")
    } else {
        Reply::new(200, body).header("content-type", "application/json")
    }
}

#[tokio::test]
async fn endpoint_follows_the_client_wire() {
    let lanes = [
        (ClientFormat::Chat, "/v1/chat/completions", "messages"),
        (ClientFormat::Claude, "/v1/messages", "messages"),
        (ClientFormat::Responses, "/v1/responses", "input"),
    ];
    for stream in [false, true] {
        for (client, path, body_key) in lanes {
            let upstream = mock(move |_, seen| reply(&seen.path, stream)).await;
            let (status, answer) = outcome(run(request("opendesign-go", MODEL, client, stream, &upstream.url)).await).await;
            let ctx = format!("{client:?} stream={stream}");
            assert_eq!(status, 200, "{ctx}: {answer}");
            let seen = only(&upstream);
            assert_eq!(seen.path, path, "{ctx}");
            assert_eq!(seen.header("authorization"), "Bearer key", "{ctx}: Bearer on every lane");
            assert!(seen.headers.get("x-api-key").is_none(), "{ctx}");
            assert!(seen.json().get(body_key).is_some(), "{ctx}: the body stays in the client's wire");
            if client == ClientFormat::Claude {
                assert_eq!(seen.header("anthropic-version"), "2023-06-01", "{ctx}");
            }
            assert!(answer.contains("pong"), "{ctx}: {answer}");
        }
    }
}

#[tokio::test]
async fn upstream_error_reaches_the_client() {
    for client in [ClientFormat::Chat, ClientFormat::Claude, ClientFormat::Responses] {
        let upstream = mock(|_, _| Reply::new(401, r#"{"error":{"message":"missing_api_key"}}"#).header("content-type", "application/json")).await;
        let (status, body) = outcome(run(request("opendesign-go", MODEL, client, false, &upstream.url)).await).await;
        assert_eq!(status, 401, "{client:?}");
        assert!(body.contains("missing_api_key"), "{client:?}: {body}");
    }
}
