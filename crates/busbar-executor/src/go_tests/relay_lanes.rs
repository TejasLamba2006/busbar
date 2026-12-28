//! An edge relay moves the dial of every lane, whatever URL the lane builds for itself.
//!
//! Go keeps the relay on the connection's client (`proxy.RelayTransport`), so each executor builds
//! its request for the real endpoint and the relay is applied at send time. Each case here points
//! the connection at a loopback relay and a provider URL that cannot be dialled: the call only
//! succeeds when it left through the relay, naming the lane's own final URL.

use busbar_core::ClientFormat;
use busbar_providers::registry::ProviderFormat;
use serde_json::{Value, json};

use super::{
    exec::{drain, exec},
    support::{Reply, mock},
};
use crate::{
    ClaudeExecutor, Executor, OpenAiExecutor,
    providers::{codex::CodexExecutor, opencode::OpenCodeExecutor},
};

struct Lane {
    name: &'static str,
    executor: &'static (dyn Executor + Sync),
    provider: &'static str,
    model: &'static str,
    url: &'static str,
    format: ProviderFormat,
    client_format: ClientFormat,
    body: Value,
    json_reply: &'static str,
    sse_reply: &'static str,
    target: &'static str,
    path: &'static str,
}

const CHAT_JSON: &str = r#"{"id":"c1","object":"chat.completion","choices":[{"index":0,"message":{"role":"assistant","content":"hi"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":1}}"#;
const CHAT_SSE: &str = "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"}}]}\n\ndata: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
const CLAUDE_JSON: &str = r#"{"id":"msg_1","type":"message","role":"assistant","model":"claude-3","content":[{"type":"text","text":"hi"}],"stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":1}}"#;
const CLAUDE_SSE: &str = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-3\",\"content\":[],\"usage\":{\"input_tokens\":1,\"output_tokens\":0}}}\n\nevent: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\nevent: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"hi\"}}\n\nevent: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\nevent: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":1}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
const RESPONSES_SSE: &str = "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"hi\"}\n\nevent: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"r1\",\"status\":\"completed\",\"output\":[{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"hi\"}]}],\"usage\":{\"input_tokens\":1,\"output_tokens\":1}}}\n\n";

fn lanes() -> Vec<Lane> {
    vec![
        Lane {
            name: "plain chat",
            executor: &OpenAiExecutor,
            provider: "openai",
            model: "gpt-4o",
            url: "https://api.relay-lane.test/v1/chat/completions",
            format: ProviderFormat::OpenAi,
            client_format: ClientFormat::Chat,
            body: json!({"model":"gpt-4o","messages":[{"role":"user","content":"hi"}]}),
            json_reply: CHAT_JSON,
            sse_reply: CHAT_SSE,
            target: "https://api.relay-lane.test",
            path: "/v1/chat/completions",
        },
        Lane {
            name: "opencode lane path",
            executor: &OpenCodeExecutor,
            provider: "opencode",
            model: "muse-spark-1.3-contributor-free",
            url: "https://opencode.ai/zen/v1",
            format: ProviderFormat::OpenAi,
            client_format: ClientFormat::Chat,
            body: json!({"model":"muse-spark-1.3-contributor-free","messages":[{"role":"user","content":"hi"}]}),
            json_reply: RESPONSES_SSE,
            sse_reply: RESPONSES_SSE,
            // The lane picks its own path per model; the relay names that final one.
            target: "https://opencode.ai",
            path: "/inference/openai/v1/responses",
        },
        Lane {
            name: "claude",
            executor: &ClaudeExecutor,
            provider: "claude",
            model: "claude-3",
            url: "https://api.relay-lane.test/v1/messages",
            format: ProviderFormat::Claude,
            client_format: ClientFormat::Claude,
            body: json!({"model":"claude-3","max_tokens":16,"messages":[{"role":"user","content":"hi"}]}),
            json_reply: CLAUDE_JSON,
            sse_reply: CLAUDE_SSE,
            target: "https://api.relay-lane.test",
            path: "/v1/messages",
        },
        Lane {
            name: "codex",
            executor: &CodexExecutor,
            provider: "codex",
            model: "gpt-5",
            url: "https://chatgpt.relay-lane.test/backend-api/codex/responses",
            format: ProviderFormat::OpenAiResponses,
            client_format: ClientFormat::Responses,
            body: json!({"model":"gpt-5","input":"hi"}),
            json_reply: RESPONSES_SSE,
            sse_reply: RESPONSES_SSE,
            target: "https://chatgpt.relay-lane.test",
            path: "/backend-api/codex/responses",
        },
    ]
}

#[tokio::test]
async fn every_lane_leaves_through_the_relay_naming_its_final_url() {
    for lane in lanes() {
        for stream in [false, true] {
            let case = format!("{} stream={stream}", lane.name);
            let (json_reply, sse_reply) = (lane.json_reply, lane.sse_reply);
            let relay = mock(move |_, request| {
                let streaming = request.json()["stream"].as_bool().unwrap_or(false);
                if streaming || sse_reply == json_reply {
                    Reply::new(200, sse_reply).header("content-type", "text/event-stream")
                } else {
                    Reply::new(200, json_reply).header("content-type", "application/json")
                }
            })
            .await;
            let mut request = exec(
                lane.provider,
                lane.model,
                lane.url,
                lane.format,
                lane.client_format,
                lane.body.clone(),
                stream,
            );
            request.conn_data.insert("relayUrl".into(), json!(relay.url));
            let response = lane
                .executor
                .execute(request)
                .await
                .unwrap_or_else(|error| panic!("{case}: {error:?}"));
            assert_eq!(response.status, 200, "{case}");
            let (body, failed) = drain(response).await;
            assert!(!failed, "{case}: {body}");
            let seen = relay.requests();
            assert_eq!(seen.len(), 1, "{case}: the relay was not the only dial");
            let sent = &seen[0];
            assert_eq!(sent.path, "/", "{case}: the dial is the relay itself");
            assert_eq!(sent.header("x-relay-target"), lane.target, "{case}");
            assert_eq!(sent.header("x-relay-path"), lane.path, "{case}");
        }
    }
}
