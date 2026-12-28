//! Batch of ported Go tests.

use super::super::{
    exec::{drain, exec},
    support::{Reply, mock},
};
use crate::{ExecBody, Executor};
use busbar_core::ClientFormat;
use busbar_providers::registry::ProviderFormat;
use serde_json::{Value, json};

#[cfg(unix)]
fn fake_agy() -> (tempfile::TempDir, String) {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let binary = dir.path().join("fakeagy");
    std::fs::write(&binary, r##"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  method=$(printf '%s' "$line" | sed -n 's/.*"method":"\([^"]*\)".*/\1/p')
  case "$method" in
    initialize) result='"protocolVersion":1,"agentInfo":{"name":"fake","version":"1"}' ;;
    session/new) result='"sessionId":"s-1"' ;;
    session/set_model) result='' ;;
    session/prompt)
      printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"PONG"}}}\n'
      result='"stopReason":"end_turn","content":[{"type":"text","text":"PONG"}]' ;;
    *) continue ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":{%s}}\n' "$id" "$result"
done
"##).unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
    (dir, binary.to_string_lossy().into_owned())
}

/// Go `t.Cleanup(agy.DefaultPool().Close)`: ends the warm worker the turn left behind.
#[cfg(unix)]
async fn end_agy_worker(account: &std::path::Path) {
    let closed = crate::acp::pool::default_pool().close_account(account.to_str().unwrap()).await;
    assert_eq!(closed, 1, "a finished agy turn keeps its worker warm");
}

/// A `ForwardAGYACP` request: the fake agent binary, an isolated account root and refresh token.
#[cfg(unix)]
fn agy_request(
    binary: &str,
    account: &std::path::Path,
    connection: &str,
    client: ClientFormat,
    stream: bool,
    max_tokens: bool,
) -> crate::ExecRequest {
    let mut body = json!({"model":"gemini-3.8-flash-high","messages":[{"role":"user","content":"ping"}],"stream":stream});
    if max_tokens {
        body["max_tokens"] = json!(64);
    }
    let mut request = exec(
        "agy-acp",
        "gemini-3.8-flash-high",
        "agy-acp://acp/stdio",
        ProviderFormat::OpenAi,
        client,
        body,
        stream,
    );
    request.credential = "access".into();
    request.connection_id = connection.into();
    request.conn_data.insert("agyPath".into(), json!(binary));
    request.conn_data.insert("accountRoot".into(), json!(account.to_string_lossy()));
    request.conn_data.insert("refreshToken".into(), json!("refresh"));
    request
}

// go: internal/proxy/executor/agy_acp_test.go::TestForwardAGYACPNonStream
#[cfg(unix)]
#[tokio::test]
async fn agy_acp_non_stream_returns_chat_completion() {
    let (_dir, binary) = fake_agy();
    let account = tempfile::tempdir().unwrap();
    let request = agy_request(&binary, account.path(), "conn-1", ClientFormat::Chat, false, false);
    let response = crate::providers::agy_acp::AgyAcpExecutor.execute(request).await.unwrap();
    assert_eq!(response.status, 200);
    let ExecBody::Buffered(bytes) = response.body else { panic!("expected JSON body") };
    let out: Value = serde_json::from_slice(&bytes).unwrap();
    // Streamed chunk plus final result are both recorded.
    assert_eq!(out.pointer("/choices/0/message/content").and_then(Value::as_str), Some("PONGPONG"), "{out}");
    end_agy_worker(account.path()).await;
}

// go: internal/proxy/executor/agy_acp_test.go::TestForwardAGYACPStream
#[cfg(unix)]
#[tokio::test]
async fn agy_acp_stream_emits_content_and_done() {
    let (_dir, binary) = fake_agy();
    let account = tempfile::tempdir().unwrap();
    let request = agy_request(&binary, account.path(), "conn-2", ClientFormat::Chat, true, false);
    let response = crate::providers::agy_acp::AgyAcpExecutor.execute(request).await.unwrap();
    assert_eq!(response.headers.get("content-type").and_then(|v| v.to_str().ok()), Some("text/event-stream"));
    let (raw, failed) = drain(response).await;
    assert!(!failed, "{raw}");
    assert!(raw.contains("PONG") && raw.contains("[DONE]"), "stream missing content/DONE: {raw}");
    end_agy_worker(account.path()).await;
}

// go: internal/proxy/executor/agy_acp_test.go::TestForwardAGYACPNonStreamClaude
#[cfg(unix)]
#[tokio::test]
async fn agy_acp_non_stream_claude_client_gets_claude_message() {
    let (_dir, binary) = fake_agy();
    let account = tempfile::tempdir().unwrap();
    let request = agy_request(&binary, account.path(), "conn-claude-ns", ClientFormat::Claude, false, true);
    let response = crate::providers::agy_acp::AgyAcpExecutor.execute(request).await.unwrap();
    assert_eq!(response.status, 200);
    let ExecBody::Buffered(bytes) = response.body else { panic!("expected JSON body") };
    let raw = String::from_utf8_lossy(&bytes).into_owned();
    // A /v1/messages client gets a Claude Message, not a Chat Completions body.
    assert!(!raw.contains("\"choices\"") && !raw.contains("chat.completion"), "Claude client received OpenAI shape: {raw}");
    let message: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(message["type"], "message", "{raw}");
    assert_eq!(message["role"], "assistant", "{raw}");
    assert!(!message["stop_reason"].as_str().unwrap_or_default().is_empty(), "missing stop_reason: {raw}");
    let text: String = message["content"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|block| block["type"] == "text")
        .filter_map(|block| block["text"].as_str())
        .collect();
    assert!(text.contains("PONG"), "Claude content missing answer: {raw}");
    end_agy_worker(account.path()).await;
}

// go: internal/proxy/executor/agy_acp_test.go::TestForwardAGYACPStreamClaude
#[cfg(unix)]
#[tokio::test]
async fn agy_acp_stream_claude_client_gets_claude_lifecycle() {
    let (_dir, binary) = fake_agy();
    let account = tempfile::tempdir().unwrap();
    let request = agy_request(&binary, account.path(), "conn-claude-s", ClientFormat::Claude, true, true);
    let response = crate::providers::agy_acp::AgyAcpExecutor.execute(request).await.unwrap();
    assert_eq!(response.headers.get("content-type").and_then(|v| v.to_str().ok()), Some("text/event-stream"));
    let (raw, failed) = drain(response).await;
    assert!(!failed, "{raw}");
    for want in ["message_start", "content_block_delta", "message_stop"] {
        assert!(raw.contains(want), "Claude stream missing {want:?}: {raw}");
    }
    assert!(!raw.contains("chat.completion.chunk") && !raw.contains("[DONE]"), "Claude stream carried OpenAI framing: {raw}");
    assert!(raw.contains("PONG"), "Claude stream missing answer text: {raw}");
    end_agy_worker(account.path()).await;
}

// go: internal/proxy/executor/agy_acp_test.go::TestAGYACPRegistered
#[tokio::test]
async fn agy_acp_is_registered_and_resolves_known_model() {
    assert!(busbar_providers::registry::get("agy-acp").is_some(), "agy-acp not in provider config");
    // The dispatcher hands agy-acp to the AGY executor: a model outside the agy catalogue is
    // rejected by it, and a known model passes that check.
    let bogus = exec("agy-acp", "not-an-agy-model", "agy-acp://acp/stdio", ProviderFormat::OpenAi, ClientFormat::Chat, json!({"model":"not-an-agy-model","messages":[]}), false);
    let Err(error) = crate::registry::executor_for("agy-acp").execute(bogus).await else { panic!("unknown model must be rejected") };
    assert!(error.to_string().contains("not in the agy catalogue"), "{error}");
    assert!(crate::providers::agy_acp::is_model("gemini-3.8-flash-high"), "known agy model did not resolve");
}

// ---- AutoClaw ----

use super::super::support::{RawServer, raw_server, read_http_request};
use crate::providers::autoclaw::AutoclawExecutor;
use futures::StreamExt;
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;

fn autoclaw_req(url: &str, body: Value, stream: bool, stall_ms: Option<u64>) -> crate::ExecRequest {
    let mut request = exec("autoclaw", "zai_glm-5.3-flash", url, ProviderFormat::OpenAi, ClientFormat::Chat, body, stream);
    request.credential = "rt-test|device-9|app-key-1".into();
    request.conn_data.insert("baseUrl".into(), json!(url));
    if let Some(ms) = stall_ms {
        request.conn_data.insert("stallTimeoutMs".into(), json!(ms));
    }
    request
}

/// Refresh answers a rotated token pair; the chat call sends `first`, waits `gap`, sends `rest`,
/// then holds the response open (`hold`) or ends it.
async fn autoclaw_upstream(first: &'static str, gap: Duration, rest: &'static str, hold: bool) -> RawServer {
    raw_server(move |_, mut stream| async move {
        let request = read_http_request(&mut stream).await;
        if request.starts_with(b"POST /userapi/v1/refresh") {
            let body = r#"{"code":0,"data":{"access_token":"at-2","refresh_token":"rt-2"}}"#;
            let reply = format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
            let _ = stream.write_all(reply.as_bytes()).await;
            return;
        }
        let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n";
        let _ = stream.write_all(head.as_bytes()).await;
        let _ = stream.write_all(format!("{:x}\r\n{first}\r\n", first.len()).as_bytes()).await;
        let _ = stream.flush().await;
        tokio::time::sleep(gap).await;
        if !rest.is_empty() {
            let _ = stream.write_all(format!("{:x}\r\n{rest}\r\n", rest.len()).as_bytes()).await;
        }
        if hold {
            tokio::time::sleep(Duration::from_secs(30)).await;
        } else {
            let _ = stream.write_all(b"0\r\n\r\n").await;
        }
    })
    .await
}

// go: internal/proxy/executor/autoclaw_test.go::TestAutoclawExecutorStreamFlushesBeforeUpstreamCloses
#[tokio::test]
async fn autoclaw_stream_relays_first_frame_before_upstream_closes() {
    const HOLD_OPEN: Duration = Duration::from_millis(400);
    let upstream = autoclaw_upstream(
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"first\"}}]}\n\n",
        HOLD_OPEN,
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\" last\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
        false,
    )
    .await;
    let request = autoclaw_req(&upstream.url, json!({"model":"zai_glm-5.3-flash","stream":true,"messages":[{"role":"user","content":"hi"}]}), true, None);
    let start = Instant::now();
    let response = AutoclawExecutor.execute(request).await.unwrap();
    let ExecBody::Stream(mut stream) = response.body else { panic!("expected SSE stream") };
    let first = stream.next().await.expect("first frame").unwrap();
    let first_byte = start.elapsed();
    let mut body = String::from_utf8_lossy(&first).into_owned();
    while let Some(chunk) = stream.next().await {
        body.push_str(&String::from_utf8_lossy(&chunk.unwrap()));
    }
    assert!(body.contains("first") && body.contains(" last"), "stream body missing frames: {body}");
    assert!(first_byte < HOLD_OPEN / 2, "first frame took {first_byte:?} while the upstream held the stream open {HOLD_OPEN:?}: the relay buffered the whole stream");
}

// go: internal/proxy/executor/autoclaw_test.go::TestAutoclawExecutorNonStreamStalledUpstreamDoesNotHang
#[tokio::test]
async fn autoclaw_non_stream_stalled_upstream_is_bounded_by_stall_timeout() {
    // Headers and one chunk on the wire, then silence: the large-prompt prefill gap.
    let upstream = autoclaw_upstream("data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"first\"}}]}\n\n", Duration::ZERO, "", true).await;
    let request = autoclaw_req(&upstream.url, json!({"model":"zai_glm-5.3-flash","stream":false}), false, Some(150));
    let start = Instant::now();
    let result = AutoclawExecutor.execute(request).await;
    let elapsed = start.elapsed();
    match result {
        Err(busbar_core::Error::Transport(message)) => assert!(message.contains("stall"), "{message}"),
        Err(error) => panic!("expected a stream stall, got {error}"),
        Ok(_) => panic!("expected a stream stall, got a response"),
    }
    assert!(elapsed < Duration::from_secs(2), "stalled non-stream read took {elapsed:?}, want it bounded by the 150ms stall timeout");
}

// go: internal/proxy/executor/autoclaw_test.go::TestAutoclawExecutorCompletedStreamStopsWatchdog
#[tokio::test]
async fn autoclaw_completed_stream_ends_at_done_without_stall_error() {
    // The upstream holds the response open after [DONE]: only the terminal frame can end the turn.
    let upstream = autoclaw_upstream("data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"}}]}\n\ndata: [DONE]\n\n", Duration::ZERO, "", true).await;
    let request = autoclaw_req(&upstream.url, json!({"model":"zai_glm-5.3-flash","stream":true}), true, Some(100));
    let response = AutoclawExecutor.execute(request).await.unwrap();
    let (body, failed) = tokio::time::timeout(Duration::from_secs(2), drain(response)).await.expect("stream did not end at [DONE]");
    assert!(!failed, "completed stream reported a false stall: {body}");
    assert!(body.contains("hi") && body.contains("[DONE]"), "{body}");
    // Past the stall budget nothing may fire for a turn that already delivered its terminal frame.
    tokio::time::sleep(Duration::from_millis(300)).await;
}

// go: internal/proxy/executor/autoclaw_test.go::TestAutoclawPersistsRotatedRefreshToken
#[tokio::test]
async fn autoclaw_persists_rotated_refresh_token() {
    use std::sync::{Arc, Mutex};
    struct Recorder(Mutex<Vec<(String, String, String)>>);
    #[async_trait::async_trait]
    impl crate::CredentialPersister for Recorder {
        async fn persist(&self, id: &str, access: &str, refresh: &str) -> busbar_core::Result<()> {
            self.0.lock().unwrap().push((id.into(), access.into(), refresh.into()));
            Ok(())
        }
    }
    let upstream = mock(|_, request| {
        if request.path == "/userapi/v1/refresh" {
            Reply::new(200, r#"{"code":0,"data":{"access_token":"Bearer at-rotated","refresh_token":"Bearer rt-rotated"}}"#).header("content-type", "application/json")
        } else {
            Reply::new(200, "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\n").header("content-type", "application/json")
        }
    })
    .await;
    let recorder = Arc::new(Recorder(Mutex::new(Vec::new())));
    crate::set_credential_persister(Some(recorder.clone()));
    let mut request = autoclaw_req(&upstream.url, json!({"model":"zai_auto","stream":false}), false, None);
    request.credential = "rt-rotation-unique|device-9|app-key-1".into();
    request.connection_id = "autoclaw-conn-1".into();
    let result = AutoclawExecutor.execute(request).await;
    crate::set_credential_persister(None);
    result.unwrap();
    let calls = recorder.0.lock().unwrap();
    assert_eq!(calls.as_slice(), [("autoclaw-conn-1".to_owned(), "Bearer at-rotated".to_owned(), "Bearer rt-rotated".to_owned())]);
}

// ---- cache-hit aliases on the SSE seam ----

async fn sse_mock(body: &'static str) -> super::super::support::Mock {
    mock(move |_, _| Reply::new(200, body).header("content-type", "text/event-stream")).await
}

// go: internal/proxy/executor/cache_hit_aliases_test.go::TestSSEStreamChatNormalized
#[tokio::test]
async fn sse_stream_chat_client_gets_nested_cached_tokens_but_accounting_keeps_base() {
    let upstream = sse_mock(concat!(
        "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"}}]}\n\n",
        "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"choices\":[],\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":40,\"prompt_cache_hit_tokens\":40}}\n\n",
        "data: [DONE]\n"
    ))
    .await;
    let request = exec("openai", "m", &upstream.url, ProviderFormat::OpenAi, ClientFormat::Chat, json!({"model":"m","stream":true,"messages":[{"role":"user","content":"hi"}]}), true);
    let response = crate::OpenAiExecutor.execute(request).await.unwrap();
    let metrics = response.metrics.clone();
    let (body, failed) = drain(response).await;
    assert!(!failed, "{body}");
    assert!(body.contains("\"cached_tokens\":40"), "Chat client bytes missing nested cached_tokens: {body}");
    assert!(body.contains("prompt_cache_hit_tokens"), "flat field must reach the client too: {body}");
    // Base accounting: the flat alias alone resolves to 0 cached tokens.
    let usage = metrics.usage().expect("accounting parser saw no usage");
    assert_eq!(usage.cached_tokens, 0, "accounting input changed (base behavior is 0 cached)");
}

// go: internal/proxy/executor/cache_hit_aliases_test.go::TestSSEStreamResponsesNativeUntouched
#[tokio::test]
async fn sse_stream_native_responses_client_frame_is_untouched() {
    let upstream = sse_mock(concat!(
        "data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":100,\"output_tokens\":40,\"prompt_cache_hit_tokens\":40}}}\n\n",
        "data: [DONE]\n"
    ))
    .await;
    let request = exec("openai", "m", &upstream.url, ProviderFormat::OpenAiResponses, ClientFormat::Responses, json!({"model":"m","stream":true,"input":"hi"}), true);
    let response = crate::ResponsesExecutor.execute(request).await.unwrap();
    let (body, failed) = drain(response).await;
    assert!(!failed, "{body}");
    assert!(body.contains("\"prompt_cache_hit_tokens\":40"), "native Responses frame lost the flat field: {body}");
    assert!(!body.contains("cached_tokens"), "native Responses frame must not gain nested cached_tokens: {body}");
}

// ---- claude_thinking_test.go ----

fn has_beta(header: &str, flag: &str) -> bool {
    header.split(',').any(|candidate| candidate.trim() == flag)
}

// go: internal/proxy/executor/claude_thinking_test.go::TestWithoutBetaFlag_AnthropicRedactThinking
#[test]
fn without_beta_flag_drops_redact_thinking_from_a_copy() {
    use busbar_providers::beta_headers::{ANTHROPIC_BETA_REDACT_THINKING as REDACT, without_beta_flag};
    use std::collections::HashMap;
    let shared = HashMap::from([
        ("anthropic-version".to_owned(), "2023-06-01".to_owned()),
        ("Anthropic-Beta".to_owned(), format!("claude-code-20250219,{REDACT},fast-mode-2026-02-01")),
    ]);
    let got = without_beta_flag(&shared, REDACT);
    assert!(!has_beta(&got["Anthropic-Beta"], REDACT), "redact-thinking still present in {:?}", got["Anthropic-Beta"]);
    assert!(has_beta(&got["Anthropic-Beta"], "claude-code-20250219") && has_beta(&got["Anthropic-Beta"], "fast-mode-2026-02-01"), "unrelated flags lost: {:?}", got["Anthropic-Beta"]);
    assert_eq!(got["anthropic-version"], "2023-06-01", "other headers lost: {got:?}");
    assert!(has_beta(&shared["Anthropic-Beta"], REDACT), "the shared registry header map was mutated");

    // A header without the flag is returned unchanged.
    let plain = HashMap::from([("Anthropic-Beta".to_owned(), "fast-mode-2026-02-01".to_owned())]);
    assert_eq!(without_beta_flag(&plain, REDACT)["Anthropic-Beta"], "fast-mode-2026-02-01");
    // A missing Anthropic-Beta header is left alone.
    assert!(without_beta_flag(&HashMap::new(), "x").is_empty());
}

// go: internal/proxy/executor/claude_thinking_test.go::TestSanitizeClaudeThinkingBody_reencodeIsDeterministic
#[test]
fn sanitize_claude_thinking_reencode_is_deterministic() {
    let body = br#"{"model":"m","thinking":{"type":"adaptive","display":"updates"},"messages":[{"role":"assistant","content":[{"type":"tool_use","id":"t","name":"x","input":{"z":1,"y":2,"x":3,"w":4,"v":5,"u":6,"t":7,"s":8}}]}]}"#;
    let sanitize = || {
        let mut map: serde_json::Map<String, Value> = serde_json::from_slice(body).unwrap();
        assert!(crate::claude_messages::sanitize_claude_thinking(&mut map), "display was not clamped");
        serde_json::to_vec(&map).unwrap()
    };
    let first = sanitize();
    assert_ne!(first.as_slice(), body.as_slice(), "display was not clamped");
    // Sorted keys keep the cached prompt prefix byte-stable across turns.
    assert!(String::from_utf8_lossy(&first).contains(r#""input":{"s":8,"t":7,"u":6,"v":5,"w":4,"x":3,"y":2,"z":1}"#));
    for _ in 0..50 {
        assert_eq!(sanitize(), first, "re-encode changed between calls");
    }
}

// ---- commandcode_*_test.go: public lanes ----

use crate::providers::commandcode::CommandCodeExecutor;

/// One NDJSON frame the way the provider sends it (Go `commandcodeFrame`).
fn commandcode_frame(data: &str) -> String {
    format!("data: {data}\n")
}

fn commandcode_ndjson() -> &'static str {
    "{\"type\":\"text-delta\",\"text\":\"ok\"}\n{\"type\":\"finish\",\"finishReason\":\"stop\"}\n"
}

// go: internal/proxy/executor/commandcode_go_test.go::TestForwardCommandCodeGo_CLIWire
#[tokio::test]
async fn commandcode_go_dials_the_cli_generate_lane_with_cli_identity() {
    let frames = commandcode_frame(r#"{"type":"text-delta","text":"hi"}"#) + &commandcode_frame(r#"{"type":"finish","finishReason":"stop"}"#);
    let upstream = mock(move |_, _| Reply::new(200, frames.clone()).header("content-type", "text/event-stream")).await;
    let run = || async {
        let mut request = exec(
            "commandcode-go",
            "deepseek/deepseek-v4-pro",
            &upstream.url,
            ProviderFormat::OpenAi,
            ClientFormat::Chat,
            json!({"model":"deepseek/deepseek-v4-pro","stream":true,"messages":[{"role":"user","content":"hi"}]}),
            true,
        );
        request.credential = "user_testkey123".into();
        request.session_id = "sess-fixed".into();
        request.upstream.auth_header = Some("Authorization".into());
        // The registry's static headers layer on top of the lane's identity.
        request.upstream.headers = vec![("x-command-code-version".into(), "1.96.2".into()), ("x-cli-environment".into(), "production".into())];
        let before = upstream.requests().len();
        let (body, failed) = drain(CommandCodeExecutor.execute(request).await.unwrap()).await;
        assert!(!failed && !body.is_empty(), "no stream body relayed to the client");
        upstream.requests().into_iter().nth(before).expect("upstream saw the request")
    };
    let first = run().await;
    let second = run().await;
    assert_eq!(first.path, "/v1/generate");
    assert_eq!(first.header("authorization"), "Bearer user_testkey123");
    assert_eq!(first.header("user-agent"), "cli");
    assert_eq!(first.header("x-command-code-version"), crate::providers::commandcode::COMMANDCODE_GO_CLI_VERSION);
    assert_eq!(first.header("x-cli-environment"), "production");
    assert!(!first.header("x-project-slug").is_empty(), "x-project-slug missing");
    assert_eq!(first.header("x-taste-learning"), "false");
    assert_eq!(first.header("accept"), "text/event-stream");
    assert_eq!(first.header("content-type"), "application/json");
    // The session identity is hashed into a UUID shared by the envelope's threadId and the
    // x-session-id header, and it is conversation-stable (decolua/9router#5006).
    let thread = first.json()["threadId"].as_str().unwrap_or_default().to_owned();
    assert!(!thread.is_empty(), "threadId missing from the envelope");
    assert_eq!(first.header("x-session-id"), thread);
    assert_eq!(second.header("x-session-id"), first.header("x-session-id"), "x-session-id changed between requests");
}

// go: internal/proxy/executor/commandcode_request_test.go::TestForwardCommandcodeRetriesTransient
#[tokio::test]
async fn commandcode_retries_a_transient_502() {
    crate::providers::commandcode::RETRY_STEP_MS.store(5, std::sync::atomic::Ordering::Relaxed);
    let upstream = mock(|call, request| {
        assert!(!request.header("x-project-slug").is_empty(), "missing x-project-slug");
        if call == 1 { Reply::new(502, "") } else { Reply::new(200, commandcode_ndjson()) }
    })
    .await;
    let mut request = exec("commandcode", "m", &upstream.url, ProviderFormat::OpenAi, ClientFormat::Chat, json!({"model":"m","messages":[{"role":"user","content":"hi"}]}), false);
    request.session_id = "s".into();
    let response = CommandCodeExecutor.execute(request).await.unwrap();
    let (body, _) = drain(response).await;
    assert_eq!(upstream.hits(), 2, "body={body}");
    assert!(body.contains("ok"), "body={body}");
}

// go: internal/handlers/chat/commandcode_handler_test.go::TestForwardCommandcodeRequest_NonStreamEmptyFoldFails
#[tokio::test]
async fn a_non_stream_reply_without_a_completion_is_a_retried_502() {
    crate::providers::commandcode::RETRY_STEP_MS.store(5, std::sync::atomic::Ordering::Relaxed);
    let upstream = mock(|_, _| Reply::new(200, "{\"type\":\"start\"}\n")).await;
    let request = exec("commandcode", "cmc/deepseek/deepseek-v4-flash", &upstream.url, ProviderFormat::OpenAi, ClientFormat::Chat, json!({"model":"cmc/deepseek/deepseek-v4-flash","messages":[{"role":"user","content":"hi"}],"stream":false}), false);
    match CommandCodeExecutor.execute(request).await {
        Err(busbar_core::Error::Upstream { status, .. }) => assert_eq!(status, 502),
        other => panic!("expected 502 from a stream with no completion, got {:?}", other.map(|response| response.status)),
    }
    assert_eq!(upstream.hits(), 3, "a 502 is retried twice");
}

// go: internal/proxy/executor/commandcode_request_test.go::TestForwardCommandcodeThreadIDStableWithoutSession
#[tokio::test]
async fn commandcode_thread_id_is_stable_without_a_client_session() {
    let upstream = mock(|_, _| Reply::new(200, commandcode_ndjson())).await;
    async fn send(upstream: &super::super::support::Mock, first_user: &str) -> String {
        let before = upstream.requests().len();
        let mut request = exec("commandcode", "m", &upstream.url, ProviderFormat::OpenAi, ClientFormat::Chat, json!({"model":"m","messages":[{"role":"user","content":first_user}]}), false);
        request.connection_id = "conn-1".into();
        CommandCodeExecutor.execute(request).await.unwrap();
        upstream.requests()[before].header("x-session-id").to_owned()
    }
    // Same prefix (system + first user turn) gives the same threadId: identical prefixes are
    // cache-compatible upstream.
    let first = send(&upstream, "hi").await;
    assert_eq!(send(&upstream, "hi").await, first, "same conversation minted a second threadId");
    assert!(uuid::Uuid::parse_str(&first).is_ok(), "threadId not a uuid: {first}");
    assert_ne!(send(&upstream, "a different first turn").await, first, "different first user turn must get a different threadId");
}

// go: internal/proxy/executor/commandcode_request_test.go::TestForwardCommandcodeSendsCurrentCLIVersion
#[tokio::test]
async fn commandcode_sends_the_current_cli_version() {
    let upstream = mock(|_, _| Reply::new(200, commandcode_ndjson())).await;
    let request = exec("commandcode", "m", &upstream.url, ProviderFormat::OpenAi, ClientFormat::Chat, json!({"model":"m","messages":[{"role":"user","content":"hi"}]}), false);
    CommandCodeExecutor.execute(request).await.unwrap();
    let seen = upstream.requests().remove(0);
    assert_eq!(seen.header("x-command-code-version"), "1.96.1", "upstream decolua/9router@de47e14a");
    assert_eq!(seen.header("user-agent"), "cli");
    assert_eq!(seen.header("x-cli-environment"), "production");
}

// go: internal/proxy/executor/commandcode_reasoning_inject_test.go::TestInjectReasoningContent_CommandCodeLane
#[test]
fn commandcode_lane_injects_reasoning_content_into_assistant_turns_only() {
    let inject = |input: &str, provider: &str| -> Value {
        serde_json::from_slice(&crate::transform_reasoning::inject_reasoning_content(input.as_bytes(), provider)).unwrap()
    };
    // commandcode with a non-deepseek model gets reasoning_content.
    let input = r#"{"model":"zai-org/GLM-5.2","messages":[{"role":"user","content":"hello"},{"role":"assistant","content":"hi"}]}"#;
    assert_eq!(inject(input, "commandcode")["messages"][1]["reasoning_content"], " ");
    // The provider rule wins over the model's tool_calls rule.
    let kimi = r#"{"model":"moonshotai/Kimi-K3.1-Pro","messages":[{"role":"user","content":"hello"},{"role":"assistant","content":"hi"}]}"#;
    assert_eq!(inject(kimi, "commandcode")["messages"][1]["reasoning_content"], " ");
    // A client-sent reasoning_content is kept verbatim.
    let sent = r#"{"model":"zai-org/GLM-5.2","messages":[{"role":"user","content":"hello"},{"role":"assistant","content":"hi","reasoning_content":"I reasoned"}]}"#;
    assert_eq!(inject(sent, "commandcode")["messages"][1]["reasoning_content"], "I reasoned");
    // User and tool turns never gain reasoning_content.
    let turns = r#"{"model":"zai-org/GLM-5.2","messages":[{"role":"user","content":"hello"},{"role":"tool","content":"result"}]}"#;
    for message in inject(turns, "commandcode")["messages"].as_array().unwrap() {
        assert!(message.get("reasoning_content").is_none(), "unexpected reasoning_content on a non-assistant turn: {message}");
    }
    // Another provider leaves the same body byte-identical.
    assert_eq!(crate::transform_reasoning::inject_reasoning_content(input.as_bytes(), "openrouter"), input.as_bytes());
}

// ---- commandcode_goat_test.go: the documented Provider API lanes ----

fn goat_request(url: &str, model: &str, client: ClientFormat, body: Value) -> crate::ExecRequest {
    let mut request = exec("commandcode-goat", model, url, ProviderFormat::OpenAi, client, body, false);
    request.credential = "user_testkey123".into();
    request.upstream.auth_header = Some("Authorization".into());
    request
}

fn json_reply(body: &'static str) -> Reply {
    Reply::new(200, body).header("content-type", "application/json")
}

// go: internal/proxy/executor/commandcode_goat_test.go::TestForwardCommandcodeGoat_RoutesToMessagesForClaude
#[tokio::test]
async fn goat_routes_a_claude_model_to_messages() {
    let upstream = mock(|_, _| json_reply(r#"{"id":"msg_1","type":"message","role":"assistant","content":[{"type":"text","text":"hi"}],"stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":1}}"#)).await;
    let mut request = goat_request(&upstream.url, "claude-haiku-5-5", ClientFormat::Claude, json!({"model":"claude-haiku-5-5","messages":[{"role":"user","content":"hi"}]}));
    request.session_id = "conversation-123".into();
    request.upstream.headers = vec![("anthropic-version".into(), "2023-06-01".into())];
    CommandCodeExecutor.execute(request).await.unwrap();
    let seen = upstream.requests().remove(0);
    assert_eq!(seen.path, "/messages");
    assert_eq!(seen.header("commandcode-session-id"), "conversation-123");
    assert_eq!(seen.header("authorization"), "Bearer user_testkey123");
    assert_eq!(seen.header("anthropic-version"), "2023-06-01");
}

// go: internal/proxy/executor/commandcode_goat_test.go::TestForwardCommandcodeGoat_RoutesToChatForOpenModel
#[tokio::test]
async fn goat_routes_an_open_model_to_chat_with_zdr() {
    let upstream = mock(|_, _| json_reply(r#"{"id":"chatcmpl-1","choices":[{"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":1}}"#)).await;
    let mut request = goat_request(&upstream.url, "zai-org/GLM-5.3", ClientFormat::Chat, json!({"model":"zai-org/GLM-5.3","messages":[{"role":"user","content":"hi"}]}));
    request.session_id = "conversation-123".into();
    request.conn_data.insert("zdr".into(), json!(true));
    CommandCodeExecutor.execute(request).await.unwrap();
    let seen = upstream.requests().remove(0);
    assert_eq!(seen.path, "/chat/completions");
    assert_eq!(seen.header("commandcode-session-id"), "conversation-123");
    assert_eq!(seen.header("authorization"), "Bearer user_testkey123");
    assert_eq!(seen.header("x-cmd-zdr"), "1");
}

// go: internal/proxy/executor/commandcode_goat_test.go::TestForwardCommandcodeGoat_RoutesResponsesClientToResponsesLane
#[tokio::test]
async fn goat_keeps_a_responses_client_on_the_responses_lane() {
    let upstream = mock(|_, _| json_reply(r#"{"id":"resp_1","status":"completed","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"ok"}]}],"usage":{"input_tokens":1,"output_tokens":1}}"#)).await;
    let mut request = goat_request(&upstream.url, "cmc-goat/deepseek/deepseek-v4.1-flash", ClientFormat::Responses, json!({"model":"cmc-goat/deepseek/deepseek-v4.1-flash","input":"hi","stream":false}));
    request.session_id = "conversation-123".into();
    CommandCodeExecutor.execute(request).await.unwrap();
    let seen = upstream.requests().remove(0);
    assert_eq!(seen.path, "/responses");
    assert_eq!(seen.header("commandcode-session-id"), "conversation-123");
    assert_eq!(seen.json()["model"], "deepseek/deepseek-v4.1-flash");
}

// go: internal/proxy/executor/commandcode_goat_test.go::TestForwardCommandcodeGoat_ClaudeClientUsesMessagesForMultiLaneModel
#[tokio::test]
async fn goat_claude_client_uses_messages_for_a_multi_lane_model() {
    let upstream = mock(|_, _| json_reply(r#"{"id":"msg_1","type":"message","role":"assistant","content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":1}}"#)).await;
    let mut request = goat_request(&upstream.url, "deepseek/deepseek-v4.1-flash", ClientFormat::Claude, json!({"model":"deepseek/deepseek-v4.1-flash","messages":[{"role":"user","content":"hi"}]}));
    // The caller's own anthropic-version and beta reach the lane (the chat layer merges them in).
    request.upstream.headers = vec![("anthropic-version".into(), "2023-06-01".into()), ("anthropic-beta".into(), "claude-code-20250219".into())];
    CommandCodeExecutor.execute(request).await.unwrap();
    let seen = upstream.requests().remove(0);
    assert_eq!(seen.path, "/messages");
    assert_eq!(seen.header("anthropic-version"), "2023-06-01");
    assert_eq!(seen.header("anthropic-beta"), "claude-code-20250219");
}

// ---- compatible_responses_test.go ----

// go: internal/proxy/executor/compatible_responses_test.go::TestForwardCompatibleResponsesSurfacesUpstreamStatus
#[tokio::test]
async fn compatible_responses_surfaces_the_upstream_status_as_a_failure() {
    // A provider error reaches the caller as its own status, not as streamed content, so account
    // fallback can try the next connection (the executors hand a non-2xx back as a buffered answer).
    let upstream = mock(|_, _| Reply::new(429, r#"{"error":{"message":"slow down"}}"#)).await;
    let request = exec("openai-compatible-responses-studio", "m", &upstream.url, ProviderFormat::OpenAiResponses, ClientFormat::Chat, json!({"model":"m","messages":[{"role":"user","content":"hi"}]}), false);
    let response = crate::ResponsesExecutor.execute(request).await.expect("the upstream status is handed back as a response");
    assert_eq!(response.status, 429);
    let ExecBody::Buffered(body) = response.body else { panic!("an error page must not stream as content") };
    assert!(String::from_utf8_lossy(&body).contains("slow down"));
}
