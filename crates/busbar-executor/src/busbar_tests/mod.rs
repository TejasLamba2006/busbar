//! Requests the Busbar-only providers send, checked on a loopback server against what Busbar's own
//! code and tests (`open-sse/providers/registry/*.js`, `tests/unit/*.test.js`) build.

mod agentrouter;
mod lanes;
mod perch;

use busbar_core::ClientFormat;
use busbar_providers::registry::{self, AuthScheme, ProviderFormat};
use serde_json::{Value, json};

use crate::{
    ClaudeExecutor, ExecRequest, ExecResponse, Executor, Upstream,
    go_tests::{
        exec::{drain, exec},
        support::Mock,
    },
};

pub(super) const CHAT_JSON: &str = r#"{"id":"c1","object":"chat.completion","created":1,"model":"m","choices":[{"index":0,"message":{"role":"assistant","content":"pong"},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":1,"total_tokens":4}}"#;
pub(super) const CHAT_SSE: &str = "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"pong\"}}]}\n\ndata: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
pub(super) const RESPONSES_JSON: &str = r#"{"id":"resp_1","object":"response","status":"completed","model":"m","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"pong"}]}],"usage":{"input_tokens":3,"output_tokens":1,"total_tokens":4}}"#;
pub(super) const RESPONSES_SSE: &str = "event: response.created\ndata: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_1\",\"output\":[]}}\n\nevent: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"pong\"}\n\nevent: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"status\":\"completed\",\"output\":[{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"pong\"}]}],\"usage\":{\"input_tokens\":3,\"output_tokens\":1,\"total_tokens\":4}}}\n\n";
pub(super) const CLAUDE_JSON: &str = r#"{"id":"msg_1","type":"message","role":"assistant","model":"m","content":[{"type":"text","text":"pong"}],"stop_reason":"end_turn","usage":{"input_tokens":3,"output_tokens":1}}"#;
pub(super) const CLAUDE_SSE: &str = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"m\",\"content\":[],\"usage\":{\"input_tokens\":3,\"output_tokens\":0}}}\n\nevent: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\nevent: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"pong\"}}\n\nevent: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\nevent: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":1}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";

/// A client request body in each wire.
pub(super) fn client_body(client: ClientFormat, model: &str, stream: bool) -> Value {
    match client {
        ClientFormat::Claude => json!({"model": model, "max_tokens": 64, "stream": stream, "messages": [{"role": "user", "content": "ping"}]}),
        ClientFormat::Responses => json!({"model": model, "stream": stream, "input": [{"type": "message", "role": "user", "content": [{"type": "input_text", "text": "ping"}]}]}),
        _ => json!({"model": model, "stream": stream, "messages": [{"role": "user", "content": "ping"}]}),
    }
}

/// The request busbar-chat hands the executor for a registry provider (`attempt.rs`): the Messages or
/// Responses endpoint when the client speaks that wire and the row names one, else the chat URL,
/// the static headers, and the credential header of that lane. `base` is the loopback server.
pub(super) fn request(id: &str, model: &str, client: ClientFormat, stream: bool, base: &str) -> ExecRequest {
    let config = registry::get(id).unwrap_or_else(|| panic!("{id} is not registered"));
    let claude_lane = client == ClientFormat::Claude && config.claude_messages_url.is_some();
    let responses_lane = client == ClientFormat::Responses && config.responses_url.is_some();
    let (url, format, header, scheme) = if claude_lane {
        (config.claude_messages_url, ProviderFormat::Claude, config.claude_auth_header.or(config.auth_header), config.claude_auth_scheme.or(config.auth_scheme))
    } else if responses_lane {
        (config.responses_url, ProviderFormat::OpenAiResponses, config.auth_header, config.auth_scheme)
    } else {
        (config.base_url, config.format.unwrap_or(ProviderFormat::OpenAi), config.auth_header, config.auth_scheme)
    };
    let url = url::Url::parse(url.expect("lane url")).expect("lane url parses");
    let mut headers: Vec<(String, String)> = config.static_headers.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())).collect();
    if claude_lane && !headers.iter().any(|(name, _)| name.eq_ignore_ascii_case("anthropic-version")) {
        headers.push(("anthropic-version".into(), "2023-06-01".into()));
    }
    let mut request = exec(id, model, &format!("{base}{}", url.path()), format, client, client_body(client, model, stream), stream);
    request.upstream = Upstream {
        url: format!("{base}{}", url.path()),
        format,
        auth_header: header.map(str::to_owned),
        auth_scheme: scheme.unwrap_or(AuthScheme::Bearer),
        headers,
    };
    request
}

/// `attempt.rs` dispatch: a Messages lane runs the Claude executor, everything else the provider's own.
pub(super) async fn run(request: ExecRequest) -> busbar_core::Result<ExecResponse> {
    let config = registry::get(&request.provider).expect("registered");
    if request.client_format == ClientFormat::Claude && config.claude_messages_url.is_some() {
        ClaudeExecutor.execute(request).await
    } else {
        crate::registry::executor_for(&request.provider.clone()).execute(request).await
    }
}

/// Status and body of an outcome, whether the executor returned the upstream error or raised it.
pub(super) async fn outcome(result: busbar_core::Result<ExecResponse>) -> (u16, String) {
    match result {
        Ok(response) => {
            let status = response.status;
            (status, drain(response).await.0)
        }
        Err(busbar_core::Error::Upstream { status, body }) => (status, body),
        Err(other) => panic!("unexpected error: {other:?}"),
    }
}

pub(super) fn only(mock: &Mock) -> crate::go_tests::support::Recorded {
    let mut seen = mock.requests();
    assert_eq!(seen.len(), 1, "one upstream call expected");
    seen.remove(0)
}
