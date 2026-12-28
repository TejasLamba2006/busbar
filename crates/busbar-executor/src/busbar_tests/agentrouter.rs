//! AgentRouter (`agentrouter.js`): GPT ids only on `/v1/responses`, Claude ids only on `/v1/messages`,
//! the Claude CLI header set on every lane.
use busbar_core::ClientFormat;

use super::*;
use crate::go_tests::support::{Reply, mock};

const GPT: &str = "gpt-6-astra";
const CLAUDE: &str = "claude-opus-5";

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

/// (client wire, model, path the request must take, marker of the answer in the client's wire)
const LANES: &[(ClientFormat, &str, &str, &str)] = &[
    (ClientFormat::Chat, GPT, "/v1/responses", "\"content\":\"pong\""),
    (ClientFormat::Chat, CLAUDE, "/v1/messages", "\"content\":\"pong\""),
    (ClientFormat::Chat, "some-new-model", "/v1/chat/completions", "\"content\":\"pong\""),
    (ClientFormat::Responses, GPT, "/v1/responses", "pong"),
    (ClientFormat::Responses, CLAUDE, "/v1/messages", "pong"),
    (ClientFormat::Claude, GPT, "/v1/responses", "pong"),
    (ClientFormat::Claude, CLAUDE, "/v1/messages", "pong"),
];

#[tokio::test]
async fn model_picks_the_endpoint_and_the_credential_header() {
    for stream in [false, true] {
        for &(client, model, path, marker) in LANES {
            let upstream = mock(move |_, seen| reply(&seen.path, stream)).await;
            // The model decides the lane, so the executor is called directly: busbar-chat sends a Messages
            // client to the Claude executor before it consults the provider's own.
            let request = request("agentrouter", model, client, stream, &upstream.url);
            let (status, answer) = outcome(crate::registry::executor_for("agentrouter").execute(request).await).await;
            let ctx = format!("{client:?} {model} stream={stream}");
            assert_eq!(status, 200, "{ctx}: {answer}");
            let seen = only(&upstream);
            assert_eq!(seen.path, path, "{ctx}");
            let body = seen.json();
            if path == "/v1/messages" {
                assert_eq!(seen.header("x-api-key"), "key", "{ctx}");
                assert!(seen.headers.get("authorization").is_none(), "{ctx}: Messages lane takes x-api-key only");
                assert_eq!(seen.header("anthropic-version"), "2023-06-01", "{ctx}");
                assert!(body.get("messages").is_some() && body.get("max_tokens").is_some(), "{ctx}: {body}");
            } else {
                assert_eq!(seen.header("authorization"), "Bearer key", "{ctx}");
                assert!(seen.headers.get("x-api-key").is_none(), "{ctx}");
            }
            if path == "/v1/responses" {
                assert!(body.get("input").is_some() && body.get("messages").is_none(), "{ctx}: {body}");
            }
            if path == "/v1/chat/completions" {
                assert!(body.get("messages").is_some(), "{ctx}: {body}");
            }
            // AgentRouter's static headers (`CLAUDE_CLI_SPOOF_HEADERS`) travel on every lane.
            assert!(seen.header("user-agent").starts_with("claude-cli/"), "{ctx}");
            assert_eq!(seen.header("x-app"), "cli", "{ctx}");
            assert_eq!(seen.header("anthropic-dangerous-direct-browser-access"), "true", "{ctx}");
            assert!(seen.header("anthropic-beta").contains("claude-code-20250219"), "{ctx}");
            assert!(answer.contains(marker), "{ctx}: {answer}");
            if stream {
                assert!(seen.header("accept").contains("text/event-stream"), "{ctx}");
            }
        }
    }
}

#[tokio::test]
async fn upstream_error_reaches_the_client() {
    for (client, model) in [(ClientFormat::Chat, GPT), (ClientFormat::Chat, CLAUDE)] {
        let upstream = mock(|_, _| Reply::new(429, r#"{"error":{"message":"slow down","type":"rate_limit_error"}}"#).header("content-type", "application/json")).await;
        let request = request("agentrouter", model, client, false, &upstream.url);
        let (status, body) = outcome(crate::registry::executor_for("agentrouter").execute(request).await).await;
        assert_eq!(status, 429, "{model}");
        assert!(body.contains("slow down"), "{model}: {body}");
    }
}
