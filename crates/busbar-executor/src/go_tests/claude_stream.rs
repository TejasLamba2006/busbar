//! internal/proxy/executor/claude_messages_test.go: the stream handlers.

use busbar_core::ClientFormat;
use busbar_providers::registry::ProviderFormat;
use serde_json::json;

use super::{
    exec::{drain, exec, sse_then_abort},
    support::{Reply, mock},
};
use crate::Executor;

const MESSAGE_START: &str = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\"}}\n\n";
const MESSAGE_STOP: &str = "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";

fn claude_request(url: &str) -> crate::ExecRequest {
    exec(
        "claude",
        "claude-sonnet-5",
        url,
        ProviderFormat::Claude,
        ClientFormat::Claude,
        json!({"model":"claude-sonnet-5","max_tokens":16,"messages":[{"role":"user","content":"hi"}]}),
        true,
    )
}

async fn run(request: crate::ExecRequest) -> (std::sync::Arc<crate::ExecMetrics>, String, bool) {
    let response = crate::ClaudeExecutor
        .execute(request)
        .await
        .expect("executor response");
    let metrics = response.metrics.clone();
    let (body, failed) = drain(response).await;
    (metrics, body, failed)
}

#[tokio::test]
async fn claude_client_captures_usage() {
    // go: internal/proxy/executor/claude_messages_test.go::TestHandleClaudeMessagesStream_ClaudeClientCapturesUsage
    let sse = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"usage\":{\"input_tokens\":100,\"cache_creation_input_tokens\":20,\"cache_read_input_tokens\":500}}}\n\nevent: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":25}}\n\n";
    let upstream =
        mock(move |_, _| Reply::new(200, sse).header("content-type", "text/event-stream")).await;
    let (metrics, _, _) = run(claude_request(&upstream.url)).await;
    let usage = metrics.usage().expect("expected usage, got none");
    assert_eq!(
        usage.prompt_tokens, 620,
        "PromptTokens want 620 (100 + 500 + 20)"
    );
    assert_eq!(usage.cached_tokens, 500);
    assert_eq!(usage.cache_creation_tokens, 20);
    assert_eq!(usage.completion_tokens, 25);
}

#[tokio::test]
async fn claude_client_drops_done_sentinel() {
    // go: internal/proxy/executor/claude_messages_test.go::TestHandleClaudeMessagesStream_ClaudeClientDropsDoneSentinel
    let sse = format!("{MESSAGE_START}{MESSAGE_STOP}data: [DONE]\n\n");
    let upstream =
        mock(move |_, _| Reply::new(200, sse.clone()).header("content-type", "text/event-stream"))
            .await;
    let (_, body, _) = run(claude_request(&upstream.url)).await;
    assert!(
        !body.contains("[DONE]"),
        "[DONE] forwarded to a Claude client:\n{body}"
    );
    assert!(
        !body.contains("event: error"),
        "a complete stream must not get an error event:\n{body}"
    );
}

#[tokio::test]
async fn claude_client_error_after_message_stop_stays_success() {
    // go: internal/proxy/executor/claude_messages_test.go::TestHandleClaudeMessagesStream_ClaudeClientErrorAfterMessageStopStaysSuccess
    let upstream = sse_then_abort(Box::leak(
        format!("{MESSAGE_START}{MESSAGE_STOP}").into_boxed_str(),
    ))
    .await;
    let (_, body, failed) = run(claude_request(&upstream.url)).await;
    assert!(
        !failed,
        "stream after message_stop must end without an error"
    );
    assert!(
        body.contains("event: message_stop"),
        "message_stop missing from client stream:\n{body}"
    );
    assert!(
        !body.contains("event: error"),
        "a complete stream must not get an error event:\n{body}"
    );
}

#[tokio::test]
async fn claude_client_reports_truncated_stream() {
    // go: internal/proxy/executor/claude_messages_test.go::TestHandleClaudeMessagesStream_ClaudeClientReportsTruncatedStream
    let sse = format!(
        "{MESSAGE_START}event: content_block_delta\ndata: {{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{{\"type\":\"text_delta\",\"text\":\"half\"}}}}\n\n"
    );
    let upstream =
        mock(move |_, _| Reply::new(200, sse.clone()).header("content-type", "text/event-stream"))
            .await;
    let (_, body, _) = run(claude_request(&upstream.url)).await;
    assert!(
        body.contains("event: error"),
        "truncated stream ended without an error event:\n{body}"
    );
}

#[tokio::test]
async fn translated_claude_error_after_message_stop_stays_success() {
    // go: internal/proxy/executor/claude_messages_test.go::TestSSEStream_TranslatedClaudeErrorAfterMessageStopStaysSuccess
    let sse = "data: {\"id\":\"msg_1\",\"model\":\"deepseek/deepseek-v4.1-flash\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hello\"},\"finish_reason\":null}]}\n\ndata: {\"id\":\"msg_1\",\"model\":\"deepseek/deepseek-v4.1-flash\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":50,\"completion_tokens\":3}}\n\n";
    let upstream = sse_then_abort(sse).await;
    let request = exec(
        "deepseek",
        "deepseek-v4.1-flash",
        &upstream.url,
        ProviderFormat::OpenAi,
        ClientFormat::Claude,
        json!({"model":"deepseek-v4.1-flash","messages":[{"role":"user","content":"hi"}]}),
        true,
    );
    let response = crate::OpenAiExecutor
        .execute(request)
        .await
        .expect("executor response");
    let (body, failed) = drain(response).await;
    assert!(
        !failed,
        "stream after message_stop must end without an error"
    );
    assert!(
        body.contains("event: message_stop"),
        "message_stop missing from client stream:\n{body}"
    );
    assert!(
        !body.contains("event: error"),
        "a complete stream must not get an error event:\n{body}"
    );
}

#[tokio::test]
async fn claude_passthrough_with_tool_map_captures_usage() {
    // go: internal/proxy/executor/claude_messages_test.go::TestSSEStream_ClaudePassthroughWithToolMapCapturesUsage
    let sse = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"usage\":{\"input_tokens\":100,\"cache_creation_input_tokens\":20,\"cache_read_input_tokens\":500}}}\n\nevent: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":25}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
    let upstream =
        mock(move |_, _| Reply::new(200, sse).header("content-type", "text/event-stream")).await;
    let (metrics, _, _) = run(claude_request(&upstream.url)).await;
    let usage = metrics.usage().expect("expected usage, got none");
    assert_eq!(
        (
            usage.prompt_tokens,
            usage.cached_tokens,
            usage.cache_creation_tokens,
            usage.completion_tokens
        ),
        (620, 500, 20, 25)
    );
}
