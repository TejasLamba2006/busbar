//! Anthropic request keys, internal retries and streams that did not finish, per client format.

use busbar_core::ClientFormat;
use busbar_providers::registry::ProviderFormat;
use serde_json::{Value, json};

use super::{
    exec::{drain, exec},
    support::{Reply, mock},
};
use crate::{ClaudeExecutor, ExecBody, Executor, OpenAiExecutor};

const CLIENTS: [ClientFormat; 3] = [ClientFormat::Chat, ClientFormat::Claude, ClientFormat::Responses];

fn hello(client: ClientFormat) -> Value {
    match client {
        ClientFormat::Responses => json!({"model":"m","input":"hi"}),
        _ => json!({"model":"m","max_tokens":64,"messages":[{"role":"user","content":"hi"}]}),
    }
}

/// The frame that reports a failure in the client's own format.
fn error_marker(client: ClientFormat) -> &'static str {
    match client {
        ClientFormat::Chat => "data: {\"error\":",
        ClientFormat::Claude => "event: error",
        ClientFormat::Responses => "response.failed",
    }
}

fn assert_no_success(body: &str) {
    for success in ["\"finish_reason\":\"stop\"", "\"stop_reason\":\"end_turn\"", "message_stop", "response.completed"] {
        assert!(!body.contains(success), "{success} reported for an unfinished stream:\n{body}");
    }
}

async fn streamed(format: ProviderFormat, client: ClientFormat, sse: &'static str) -> (String, bool) {
    let upstream = mock(move |_, _| Reply::new(200, sse).header("content-type", "text/event-stream")).await;
    let request = exec("openai-compatible-x", "m", &upstream.url, format, client, hello(client), true);
    let response = if format == ProviderFormat::Claude {
        ClaudeExecutor.execute(request).await.unwrap()
    } else {
        OpenAiExecutor.execute(request).await.unwrap()
    };
    drain(response).await
}

#[tokio::test]
async fn cut_and_failed_streams_are_errors_for_every_client() {
    const CHAT_CUT: &str = "data: {\"id\":\"c\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"half\"}}]}\n\n";
    const CLAUDE_CUT: &str = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m\",\"model\":\"c\"}}\n\nevent: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"half\"}}\n\n";
    const CLAUDE_ERROR: &str = "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"half\"}}\n\nevent: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}\n\n";
    const RESPONSES_FAILED: &str = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"half\"}\n\ndata: {\"type\":\"response.failed\",\"response\":{\"status\":\"failed\",\"error\":{\"code\":\"server_error\",\"message\":\"boom\"}}}\n\n";
    for client in CLIENTS {
        for (format, sse) in [
            (ProviderFormat::OpenAi, CHAT_CUT),
            (ProviderFormat::Claude, CLAUDE_CUT),
            (ProviderFormat::Claude, CLAUDE_ERROR),
            (ProviderFormat::OpenAiResponses, RESPONSES_FAILED),
        ] {
            let (body, failed) = streamed(format, client, sse).await;
            assert!(failed, "{client:?} {format:?} counted as served:\n{body}");
            assert!(body.contains("half"), "{client:?} {format:?}: {body}");
            assert!(body.contains(error_marker(client)), "{client:?} {format:?}: {body}");
            assert_no_success(&body);
        }
    }
}

#[tokio::test]
async fn a_done_sentinel_without_a_finish_reason_still_serves() {
    for client in CLIENTS {
        let (body, failed) = streamed(
            ProviderFormat::OpenAi,
            client,
            "data: {\"id\":\"c\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"all\"}}]}\n\ndata: [DONE]\n\n",
        )
        .await;
        assert!(!failed, "{client:?}: {body}");
    }
}

#[tokio::test]
async fn claude_stream_usage_reaches_chat_and_responses_clients() {
    const SSE: &str = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m\",\"model\":\"c\",\"usage\":{\"input_tokens\":100,\"cache_read_input_tokens\":500}}}\n\nevent: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"ok\"}}\n\nevent: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":25}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
    for (client, want) in [(ClientFormat::Chat, "\"prompt_tokens\":600"), (ClientFormat::Responses, "\"input_tokens\":600")] {
        let upstream = mock(|_, _| Reply::new(200, SSE).header("content-type", "text/event-stream")).await;
        let request = exec("claude", "claude-sonnet-5", &upstream.url, ProviderFormat::Claude, client, hello(client), true);
        let response = ClaudeExecutor.execute(request).await.unwrap();
        let metrics = response.metrics.clone();
        let (body, failed) = drain(response).await;
        assert!(!failed && body.contains(want), "{client:?}: {body}");
        let usage = metrics.usage().expect("usage");
        assert_eq!((usage.prompt_tokens, usage.cached_tokens, usage.completion_tokens), (600, 500, 25), "{client:?}");
    }
}

#[tokio::test]
async fn recovered_retry_is_translated_for_each_client_format() {
    for client in CLIENTS {
        let upstream = mock(|n, _| {
            if n == 1 {
                Reply::new(400, r#"{"error":{"code":"unsupported_tool_choice"}}"#)
            } else {
                Reply::new(200, "data: {\"id\":\"c\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":7,\"completion_tokens\":2}}\n\ndata: [DONE]\n\n")
                    .header("content-type", "text/event-stream")
            }
        })
        .await;
        let mut body = hello(client);
        let (tool, choice) = match client {
            ClientFormat::Chat => (json!({"type":"function","function":{"name":"run"}}), json!({"type":"function","function":{"name":"run"}})),
            ClientFormat::Claude => (json!({"name":"run","input_schema":{"type":"object"}}), json!({"type":"tool","name":"run"})),
            ClientFormat::Responses => (json!({"type":"function","name":"run","parameters":{"type":"object"}}), json!({"type":"function","name":"run"})),
        };
        body["tools"] = json!([tool]);
        body["tool_choice"] = choice;
        let request = exec("openai-compatible-x", "m", &upstream.url, ProviderFormat::OpenAi, client, body, true);
        let response = OpenAiExecutor.execute(request).await.unwrap();
        assert_eq!(upstream.hits(), 2, "{client:?}");
        assert!(matches!(response.body, ExecBody::Stream(_)), "{client:?}: retry was buffered");
        let metrics = response.metrics.clone();
        let (body, failed) = drain(response).await;
        let want = match client {
            ClientFormat::Chat => "\"content\":\"ok\"",
            ClientFormat::Claude => "message_stop",
            ClientFormat::Responses => "response.completed",
        };
        assert!(!failed && body.contains(want), "{client:?}: {body}");
        assert_eq!(metrics.usage().expect("usage").completion_tokens, 2, "{client:?}");
    }
}

#[tokio::test]
async fn anthropic_gets_only_messages_api_keys_and_native_bodies_pass() {
    let extras = json!({"stop":"END","presence_penalty":0.5,"frequency_penalty":0.5,"seed":1,"user":"u","logit_bias":{},"text":{},"truncation":"auto","service_tier":"flex"});
    for client in CLIENTS {
        let upstream = mock(|_, _| {
            Reply::new(200, r#"{"id":"m","type":"message","role":"assistant","content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn"}"#)
                .header("content-type", "application/json")
        })
        .await;
        let mut body = hello(client);
        if client == ClientFormat::Claude {
            body["context_management"] = json!({"edits":[]});
            body["stop_sequences"] = json!(["END"]);
            body["metadata"] = json!({"user_id":"u"});
        } else {
            for (key, value) in extras.as_object().unwrap() {
                body[key.as_str()] = value.clone();
            }
        }
        let request = exec("claude", "claude-sonnet-5", &upstream.url, ProviderFormat::Claude, client, body, false);
        ClaudeExecutor.execute(request).await.unwrap();
        let sent = upstream.requests()[0].json();
        assert_eq!(sent["stop_sequences"], json!(["END"]), "{client:?}: {sent}");
        for key in extras.as_object().unwrap().keys() {
            assert!(sent.get(key).is_none(), "{client:?} sent {key}: {sent}");
        }
        if client == ClientFormat::Claude {
            assert_eq!(sent["context_management"], json!({"edits":[]}));
            assert_eq!(sent["metadata"]["user_id"], "u");
        }
    }
}
