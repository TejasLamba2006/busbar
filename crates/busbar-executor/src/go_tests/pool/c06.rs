//! Batch of ported Go tests.

use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
    time::Duration,
};

use bytes::Bytes;
use http::{HeaderMap, HeaderValue};
use busbar_core::ClientFormat;
use busbar_providers::registry::ProviderFormat;
use serde_json::{Value, json};

use super::super::{
    exec::{drain, exec},
    support::{Reply, mock},
};
use crate::{
    ExecRequest, Executor,
    claude_messages::ensure_claude_messages_for,
    providers::{
        opencode::OpenCodeExecutor,
        opencode_acp::OpenCodeAcpExecutor,
        opencode_gate_shape,
        opencode_hosted_web::{self as web, HostedReq, HostedWebPlan, Served, WebTools},
        opencode_lane::{LaneCtx, LaneError, LaneResponse},
    },
};

const MINIMAX_MESSAGE: &str = r#"{"id":"msg_test","type":"message","role":"assistant","model":"MiniMax-M2","content":[{"type":"text","text":"hi"}],"stop_reason":"end_turn"}"#;
const MINIMAX_WAIT_ENV: &str = "MINIMAX_CODE_RESPONSE_HEADERS_TIMEOUT_MS";

/// A Chat Completions client on a Claude-format MiniMax Code upstream (Go `newMinimaxToolCallRequest`).
fn minimax_request(provider: &str, url: &str, stream: bool) -> ExecRequest {
    let mut request = exec(
        provider,
        "MiniMax-M2",
        url,
        ProviderFormat::Claude,
        ClientFormat::Chat,
        json!({"model":"MiniMax-M2","messages":[{"role":"user","content":"run terminal"}]}),
        stream,
    );
    request.credential = "test-token".into();
    request.conn_data.insert("authType".into(), json!("oauth"));
    request
}

// go: internal/proxy/executor/minimax_code_test.go::TestMinimaxCodeHeadersAgentIdDefaultsToMain
#[tokio::test]
async fn minimax_code_agent_id_defaults_to_main() {
    let upstream = mock(|_, _| {
        Reply::new(200, MINIMAX_MESSAGE).header("content-type", "application/json")
    })
    .await;
    let executor = crate::registry::executor_for("minimax-code");
    executor
        .execute(minimax_request("minimax-code", &upstream.url, false))
        .await
        .expect("minimax-code response");
    let seen = upstream.requests();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].header("x-mavis-agent-id"), "main");
    assert_eq!(seen[0].header("x-api-key"), "sk-xxx");
    assert!(
        !seen[0].header("x-mavis-timezone-offset").is_empty(),
        "the gateway reads the client offset from X-Mavis-Timezone-Offset"
    );
    assert!(!seen[0].header("x-mavis-session-id").is_empty());
    assert_eq!(seen[0].header("authorization"), "Bearer test-token");
}

fn set_minimax_wait(raw: &str) {
    // The test owns this variable and clears the shared one: no other test reads either.
    unsafe {
        std::env::set_var(MINIMAX_WAIT_ENV, raw);
        std::env::remove_var("FETCH_CONNECT_TIMEOUT_MS");
    }
}

// go: internal/proxy/executor/minimax_code_test.go::TestForwardMinimaxCodeResponseHeaderTimeout
#[tokio::test]
async fn minimax_code_response_header_timeout() {
    for provider in ["minimax-code", "minimax-code-global"] {
        // Both regions must dispatch to this executor, or the bound below never reaches the
        // global lane: an unported executor answers 501 instead of serving the request.
        let executor = crate::registry::executor_for(provider);
        let upstream = mock(|_, _| {
            Reply::new(200, MINIMAX_MESSAGE)
                .header("content-type", "application/json")
                .delayed(Duration::from_millis(400))
        })
        .await;

        set_minimax_wait("30000");
        let served = executor
            .execute(minimax_request(provider, &upstream.url, false))
            .await
            .expect("a wait longer than the delay serves the request");
        assert_eq!(served.status, 200, "{provider}");

        set_minimax_wait("50");
        let refused = executor
            .execute(minimax_request(provider, &upstream.url, false))
            .await
            .err()
            .expect("a wait shorter than the delay refuses the request");
        assert!(
            refused
                .to_string()
                .contains("timeout awaiting response headers"),
            "{provider}: {refused}"
        );
        // The lane's wait never reaches another provider: every other one keeps the global bound.
        assert_eq!(
            crate::pool::response_header_timeout_for("openai"),
            busbar_policy::constants::DEFAULT_RESPONSE_HEADER_TIMEOUT,
            "{provider}"
        );

        // Unset, invalid and non-positive all fall back to the shared behaviour: with both
        // variables unusable the lane keeps the 2-minute wait and serves the request.
        for raw in ["", "not-a-number", "0", "-5"] {
            set_minimax_wait(raw);
            let served = executor
                .execute(minimax_request(provider, &upstream.url, false))
                .await
                .unwrap_or_else(|error| panic!("{provider} {raw:?}: {error}"));
            assert_eq!(served.status, 200, "{provider} {raw:?}");
        }

        // Two turns reuse one pooled client, so the lane keeps its connections.
        set_minimax_wait("30000");
        let pool = crate::pool::shared_http_pool();
        let first = pool
            .client(None, "rustls", &upstream.url, true)
            .await
            .expect("first turn client");
        let second = pool
            .client(None, "rustls", &upstream.url, true)
            .await
            .expect("second turn client");
        assert!(
            std::sync::Arc::ptr_eq(&first, &second),
            "consecutive turns built separate clients, so the connection pool is not reused"
        );
    }
    unsafe { std::env::remove_var(MINIMAX_WAIT_ENV) };
}

const TOOL_CALL_ERROR_STREAM: &str = concat!(
    "event: message_start\n",
    "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"model\":\"MiniMax-M2\",\"usage\":{\"input_tokens\":10,\"output_tokens\":1}}}\n\n",
    "event: content_block_start\n",
    "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_01\",\"name\":\"terminal\",\"input\":{}}}\n\n",
    "event: content_block_delta\n",
    "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"cmd\\\":\"}}\n\n",
    "event: error\n",
    "data: {\"type\":\"error\",\"error\":{\"type\":\"api_error\",\"message\":\"tool call failed: invalid arguments\"}}\n\n",
);

// go: internal/proxy/executor/minimax_code_toolcall_test.go::TestForwardMinimaxCodeSurfacesStreamToolCallError
#[tokio::test]
async fn minimax_code_surfaces_stream_tool_call_error() {
    let upstream = mock(|_, _| {
        Reply::new(200, TOOL_CALL_ERROR_STREAM).header("content-type", "text/event-stream")
    })
    .await;
    let response = crate::registry::executor_for("minimax-code")
        .execute(minimax_request("minimax-code", &upstream.url, true))
        .await
        .expect("the stream opens");
    let (body, failed) = drain(response).await;
    assert!(
        failed,
        "a provider error event was reported as a served turn: {body}"
    );
    assert!(
        body.contains("tool call failed: invalid arguments"),
        "stream body = {body:?}, want the provider's error message in-band"
    );
    assert!(
        !body.contains("network_error"),
        "stream body fabricated a network_error finish_reason: {body:?}"
    );
    assert!(
        body.contains("data: [DONE]"),
        "stream body = {body:?}, want the closing [DONE] after the error frame"
    );
}

// go: internal/proxy/executor/minimax_code_toolcall_test.go::TestForwardMinimaxCodeSurfacesNonStreamToolCallError
#[tokio::test]
async fn minimax_code_surfaces_non_stream_tool_call_error() {
    let upstream = mock(|_, _| {
        Reply::new(
            200,
            r#"{"type":"error","error":{"type":"api_error","message":"tool call failed: invalid arguments"}}"#,
        )
        .header("content-type", "application/json")
    })
    .await;
    let error = crate::registry::executor_for("minimax-code")
        .execute(minimax_request("minimax-code", &upstream.url, false))
        .await
        .err()
        .expect("a 200 provider error body was translated into a served completion");
    let busbar_core::Error::Upstream { body, .. } = &error else {
        panic!("err = {error}, want an upstream error the fallback layer can classify");
    };
    assert!(
        body.contains("tool call failed: invalid arguments"),
        "error = {body:?}, want the provider's message"
    );
}

const TOOL_CALL_RECOVERY_STREAM: &str = concat!(
    "event: message_start\n",
    "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"model\":\"MiniMax-M2\",\"usage\":{\"input_tokens\":10,\"output_tokens\":1}}}\n\n",
    "event: content_block_start\n",
    "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
    "event: content_block_delta\n",
    "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"recovered answer\"}}\n\n",
    "event: error\n",
    "data: {\"type\":\"error\",\"error\":{\"type\":\"api_error\",\"message\":\"transient upstream hiccup\"}}\n\n",
    "event: content_block_stop\n",
    "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
    "event: message_delta\n",
    "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":5}}\n\n",
    "event: message_stop\n",
    "data: {\"type\":\"message_stop\"}\n\n",
    "data: [DONE]\n\n",
);

// go: internal/proxy/executor/minimax_code_toolcall_test.go::TestForwardMinimaxCodeServesStreamRecoveredAfterToolCallError
#[tokio::test]
async fn minimax_code_serves_stream_recovered_after_tool_call_error() {
    let upstream = mock(|_, _| {
        Reply::new(200, TOOL_CALL_RECOVERY_STREAM).header("content-type", "text/event-stream")
    })
    .await;
    let response = crate::registry::executor_for("minimax-code")
        .execute(minimax_request("minimax-code", &upstream.url, true))
        .await
        .expect("the stream opens");
    let (body, failed) = drain(response).await;
    assert!(!failed, "failed a recovered completion: {body:?}");
    assert!(
        body.contains("recovered answer"),
        "stream body = {body:?}, want the recovered answer served"
    );
    assert_eq!(
        body.matches("data: [DONE]").count(),
        1,
        "stream body closed more than once: {body:?}"
    );
    assert!(
        !body.contains("transient upstream hiccup"),
        "stream body leaked the swallowed error frame: {body:?}"
    );
}

// go: internal/proxy/executor/minimax_code_toolcall_test.go::TestForwardMinimaxCodeNonStreamAppCodeIsNotAnHTTPStatus
#[tokio::test]
async fn minimax_code_non_stream_app_code_is_not_an_http_status() {
    let upstream = mock(|_, _| {
        Reply::new(
            200,
            r#"{"type":"error","error":{"code":404,"message":"model_not_found"}}"#,
        )
        .header("content-type", "application/json")
    })
    .await;
    let error = crate::registry::executor_for("minimax-code")
        .execute(minimax_request("minimax-code", &upstream.url, false))
        .await
        .err()
        .expect("a 200 provider error body was translated into a served completion");
    let busbar_core::Error::Upstream { status, body } = &error else {
        panic!("err = {error}, want an upstream error the fallback layer can classify");
    };
    assert_eq!(
        *status, 502,
        "the application code 404 is not an HTTP status"
    );
    assert!(
        body.contains("model_not_found"),
        "error = {body:?}, want the provider's message"
    );
}

fn output_config_of(body: &[u8]) -> Value {
    serde_json::from_slice::<Value>(body).expect("JSON body")["output_config"].clone()
}

// go: internal/proxy/executor/minimax_m4_output_config_test.go::TestMiniMaxM4KeepsOutputConfig
#[test]
fn minimax_m4_keeps_output_config() {
    let body = json!({"model":"MiniMax-M4","messages":[{"role":"user","content":"hi"}],"output_config":{"effort":"high"}});
    let bytes = serde_json::to_vec(&body).unwrap();
    for provider in ["minimax", "minimax-cn"] {
        let out = ensure_claude_messages_for(&bytes, provider, "MiniMax-M4");
        assert_eq!(
            output_config_of(&out)["effort"],
            "high",
            "{provider}/MiniMax-M4 output_config = {}, want effort high kept",
            output_config_of(&out)
        );
    }

    // A legacy model on the same lane still drops it.
    let legacy = json!({"model":"MiniMax-M3","messages":[{"role":"user","content":"hi"}],"output_config":{"effort":"high"}});
    let out = ensure_claude_messages_for(&serde_json::to_vec(&legacy).unwrap(), "minimax", "MiniMax-M3");
    assert!(
        serde_json::from_slice::<Value>(&out).unwrap().get("output_config").is_none(),
        "legacy MiniMax-M3 output_config kept, want dropped"
    );

    // Passthrough lane: M4 untouched, legacy stripped.
    let mut passthrough = body.clone();
    crate::providers::minimax_code::strip_output_config(&mut passthrough, "MiniMax-M4");
    assert_eq!(passthrough, body, "passthrough M4 changed body");
    let mut passthrough_legacy = legacy.clone();
    crate::providers::minimax_code::strip_output_config(&mut passthrough_legacy, "MiniMax-M3");
    assert!(
        passthrough_legacy.get("output_config").is_none(),
        "passthrough legacy output_config kept, want dropped"
    );
}

// go: internal/proxy/executor/minimax_output_config_test.go::TestStripMinimaxOutputConfig
#[test]
fn strip_minimax_output_config() {
    // The Go row "passes through unchanged on invalid JSON" has no Rust form: the passthrough
    // body is already a parsed `Value` by the time the executor strips it.
    let cases = [
        (
            "strips output_config",
            json!({"model":"m","messages":[{"role":"user","content":"hi"}],"output_config":{"effort":"high"}}),
            json!({"messages":[{"role":"user","content":"hi"}],"model":"m"}),
        ),
        (
            "passes through unchanged when no output_config",
            json!({"model":"m","messages":[{"role":"user","content":"hi"}],"max_tokens":1024}),
            json!({"model":"m","messages":[{"role":"user","content":"hi"}],"max_tokens":1024}),
        ),
        (
            "strips empty output_config",
            json!({"model":"m","output_config":{}}),
            json!({"model":"m"}),
        ),
    ];
    for (name, mut body, want) in cases {
        crate::providers::minimax_code::strip_output_config(&mut body, "");
        assert_eq!(body, want, "{name}");
        assert!(body.get("output_config").is_none(), "{name}: output_config still present");
    }
}

// go: internal/proxy/executor/minimax_output_config_test.go::TestEnsureClaudeMessagesFor_MinimaxStripsOutputConfig
#[test]
fn ensure_claude_messages_minimax_strips_output_config() {
    let input = br#"{"model":"m","messages":[{"role":"user","content":"hi"}],"reasoning_effort":"high","output_config":{"effort":"high"}}"#;
    for provider in ["minimax", "minimax-cn"] {
        let out = ensure_claude_messages_for(input, provider, "m");
        assert!(
            output_config_of(&out).is_null(),
            "expected output_config stripped for {provider}, found {}",
            output_config_of(&out)
        );
    }
    let claude = ensure_claude_messages_for(input, "claude", "claude-haiku-5-5");
    assert!(
        !output_config_of(&claude).is_null(),
        "expected output_config preserved for claude"
    );
    // minimax-code (translated lane) keeps it: the strip happens in the passthrough branch.
    for provider in ["minimax-code", "minimax-code-global"] {
        let out = ensure_claude_messages_for(input, provider, "m");
        assert!(
            !output_config_of(&out).is_null(),
            "expected output_config preserved for {provider}"
        );
    }
}

/// What a /responses upstream sends for the body `build_responses_body` makes: `stream:true` is
/// forced, so an event stream comes back even when the client asked for a single JSON answer.
pub(super) fn responses_event_stream(text: &str) -> String {
    format!(
        "event: response.output_text.delta\ndata: {{\"type\":\"response.output_text.delta\",\"delta\":\"{text}\"}}\n\nevent: response.completed\ndata: {{\"type\":\"response.completed\"}}\n\n"
    )
}

// The second-turn request an agent client sends after executing the model's first tool call. On
// the chat lane the gate's adapter answers 400 validation_error for the tool result, so the
// history must travel on the Responses lane, where the converter emits a plain string output.
const MUSE_EMBER_TOOL_HISTORY: &str = r#"{
    "model":"oc/muse-ember-1.1-free",
    "stream":false,
    "messages":[
        {"role":"system","content":"You are a coding assistant."},
        {"role":"user","content":"cek cuaca jakarta"},
        {"role":"assistant","content":"","tool_calls":[
            {"id":"call_e1","type":"function","function":{"name":"get_weather","arguments":"{\"city\":\"Jakarta\"}"}}
        ]},
        {"role":"tool","tool_call_id":"call_e1","content":"sunny, 31C"}
    ],
    "tools":[{"type":"function","function":{"name":"get_weather","description":"weather","parameters":{"type":"object","properties":{"city":{"type":"string"}}}}}]
}"#;

/// The wire body is Responses-shaped and the tool result carries its text in `output`.
fn assert_muse_ember_responses_body(body: &[u8]) {
    let parsed: Value = serde_json::from_slice(body).expect("upstream body is JSON");
    let shown = String::from_utf8_lossy(body);
    assert!(
        parsed.get("messages").is_none(),
        "chat messages leaked to the responses endpoint: {shown}"
    );
    assert_eq!(
        parsed["model"], "muse-ember-1.1-free",
        "model must be the bare catalog id"
    );
    let items = parsed["input"].as_array().cloned().unwrap_or_default();
    assert!(!items.is_empty(), "expected a non-empty input array, got: {shown}");
    let (mut saw_call, mut saw_output) = (false, false);
    for (index, item) in items.iter().enumerate() {
        match item["type"].as_str() {
            Some("function_call") => saw_call |= item["call_id"] == "call_e1",
            Some("function_call_output") => {
                let text = item["output"]
                    .as_str()
                    .unwrap_or_else(|| panic!("input[{index}] output is not a string: {shown}"));
                saw_output |= item["call_id"] == "call_e1" && text == "sunny, 31C";
            }
            _ => {}
        }
    }
    assert!(saw_call, "missing function_call call_e1 in {shown}");
    assert!(
        saw_output,
        "missing function_call_output for call_e1 with the tool result text in {shown}"
    );
}

fn muse_ember_request(provider: &str, url: &str, body: &str) -> ExecRequest {
    let mut request = exec(
        provider,
        "",
        url,
        ProviderFormat::OpenAi,
        ClientFormat::Chat,
        serde_json::from_str(body).expect("muse ember body"),
        false,
    );
    request.credential = String::new();
    request
}

// go: internal/proxy/executor/muse_ember_lane_test.go::TestForwardOpencode_MuseEmberToolHistoryUsesResponses
#[tokio::test]
async fn muse_ember_tool_history_uses_responses() {
    let upstream = mock(|_, _| {
        Reply::new(200, responses_event_stream("done")).header("content-type", "text/event-stream")
    })
    .await;
    let request = muse_ember_request(
        "opencode",
        &format!("{}/chat/completions", upstream.url),
        MUSE_EMBER_TOOL_HISTORY,
    );
    let response = OpenCodeExecutor.execute(request).await.expect("ForwardOpencode");
    assert_eq!(response.status, 200);
    let seen = upstream.requests();
    assert_eq!(seen.len(), 1);
    assert!(
        seen[0].path.ends_with("/responses"),
        "muse-ember must travel the responses lane, got path {:?}",
        seen[0].path
    );
    assert_muse_ember_responses_body(&seen[0].body);
}

// go: internal/proxy/executor/muse_ember_lane_test.go::TestForwardOpencodeGoFree_MuseEmberUsesResponses
#[tokio::test]
async fn go_free_muse_ember_uses_responses() {
    let upstream = mock(|_, _| {
        Reply::new(200, responses_event_stream("done")).header("content-type", "text/event-stream")
    })
    .await;
    let request = muse_ember_request(
        "opencode-go",
        &format!("{}/zen/go/v1/chat/completions", upstream.url),
        &MUSE_EMBER_TOOL_HISTORY.replacen("oc/muse-ember-1.1-free", "ocg/muse-ember-1.1-free", 1),
    );
    let response = OpenCodeExecutor.execute(request).await.expect("ForwardOpencodeGo");
    assert_eq!(response.status, 200);
    let seen = upstream.requests();
    assert_eq!(seen.len(), 1);
    assert_eq!(
        seen[0].path, "/inference/openai/v1/responses",
        "go free lane must reach the inference responses gate"
    );
    assert_muse_ember_responses_body(&seen[0].body);
}

#[cfg(unix)]
const FAKE_OPENCODE: &str = r##"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  method=$(printf '%s' "$line" | sed -n 's/.*"method":"\([^"]*\)".*/\1/p')
  case "$method" in
    initialize) result='"protocolVersion":1,"agentInfo":{"name":"fake","version":"1"}' ;;
    session/new) result='"sessionId":"s-1","configOptions":[{"id":"model","name":"Model","category":"model","type":"select","currentValue":"opencode/big-pickle","options":[{"value":"opencode/big-pickle"},{"value":"opencode/muse-ember-1.1-free"}]}]' ;;
    session/set_config_option) result='' ;;
    session/prompt)
      printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s-1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"PONG"}}}}\n'
      result='"stopReason":"end_turn","content":[{"type":"text","text":"PONG"}]' ;;
    *) continue ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":{%s}}\n' "$id" "$result"
done
"##;

/// Go `buildFakeOpenCode`: an ACP-speaking stand-in for the OpenCode CLI, answering the handshake
/// the real CLI uses (initialize, session/new, session/set_config_option, session/prompt).
#[cfg(unix)]
fn fake_opencode() -> (tempfile::TempDir, ExecRequest) {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let binary = dir.path().join("fakeopencode");
    std::fs::write(&binary, FAKE_OPENCODE).unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut request = exec(
        "opencode-acp",
        "big-pickle",
        "opencode-acp://acp/stdio",
        ProviderFormat::OpenAi,
        ClientFormat::Chat,
        json!({"model":"big-pickle","messages":[{"role":"user","content":"ping"}],"stream":false}),
        false,
    );
    request
        .conn_data
        .insert("opencodePath".into(), json!(binary.to_string_lossy()));
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    request
        .conn_data
        .insert("opencodeHome".into(), json!(home.to_string_lossy()));
    (dir, request)
}

// go: internal/proxy/executor/opencode_acp_test.go::TestForwardOpenCodeACPNonStream
#[cfg(unix)]
#[tokio::test]
async fn opencode_acp_non_stream() {
    let (_dir, request) = fake_opencode();
    let response = OpenCodeAcpExecutor.execute(request).await.expect("ForwardOpenCodeACP");
    assert_eq!(response.status, 200);
    let (body, failed) = drain(response).await;
    assert!(!failed, "{body}");
    let out: Value = serde_json::from_str(&body).unwrap_or_else(|error| panic!("decode response: {error}: {body}"));
    assert!(
        out["choices"][0]["message"]["content"]
            .as_str()
            .is_some_and(|content| content.contains("PONG")),
        "unexpected content: {body}"
    );
}

// go: internal/proxy/executor/opencode_acp_test.go::TestForwardOpenCodeACPStream
#[cfg(unix)]
#[tokio::test]
async fn opencode_acp_stream() {
    let (_dir, mut request) = fake_opencode();
    request.stream = true;
    request.body["stream"] = json!(true);
    let response = OpenCodeAcpExecutor.execute(request).await.expect("ForwardOpenCodeACP");
    assert_eq!(
        response.headers.get("content-type").and_then(|value| value.to_str().ok()),
        Some("text/event-stream")
    );
    let (raw, failed) = drain(response).await;
    assert!(!failed, "{raw}");
    assert!(
        raw.contains("PONG") && raw.contains("[DONE]"),
        "stream missing content/DONE: {raw}"
    );
}

// go: internal/proxy/executor/opencode_acp_test.go::TestForwardOpenCodeACPUnknownModelFails
#[cfg(unix)]
#[tokio::test]
async fn opencode_acp_unknown_model_fails() {
    let (_dir, mut request) = fake_opencode();
    request.body = json!({"model":"not-a-model","messages":[{"role":"user","content":"ping"}]});
    let error = OpenCodeAcpExecutor
        .execute(request)
        .await
        .err()
        .expect("unknown model was served");
    assert!(
        error.to_string().contains("not in the opencode catalogue"),
        "error = {error}, want the catalogue error"
    );
}

// go: internal/proxy/executor/opencode_acp_test.go::TestOpenCodeACPRegistered
#[test]
fn opencode_acp_registered() {
    let before = crate::executors::UNPORTED_BUILT.with(std::cell::Cell::get);
    let _ = crate::registry::executor_for("opencode-acp");
    assert_eq!(
        crate::executors::UNPORTED_BUILT.with(std::cell::Cell::get),
        before,
        "opencode-acp executor not registered"
    );
    assert!(
        busbar_providers::registry::get("opencode-acp").is_some(),
        "opencode-acp not in the provider config"
    );
    assert!(
        busbar_providers::models::provider_models_for("opencode-acp").is_some(),
        "opencode-acp has no published models"
    );
    assert!(
        crate::providers::opencode_acp::resolve_model("big-pickle").is_some(),
        "a published opencode model did not resolve"
    );
}

// go: internal/proxy/executor/opencode_deepseek_test.go::TestForwardOpencodeGo_DeepSeekStripsResponseFormat
#[tokio::test]
async fn go_deepseek_strips_response_format() {
    let upstream = mock(|_, request| {
        let parsed = request.json();
        let model = parsed["model"].as_str().unwrap_or_default();
        let kept = parsed.get("response_format").is_some_and(|format| !format.is_null());
        let drops = ["deepseek-chat", "deepseek-flash", "deepseek-v4-pro", "deepseek-v4.1-flash"]
            .contains(&model);
        let verdict = match (drops, kept) {
            (true, true) => Some("response_format should be stripped"),
            (false, false) => Some("response_format should be kept"),
            _ => None,
        };
        let body = match verdict {
            Some(message) => json!({"error":{"message":message}}).to_string(),
            None => r#"{"choices":[{"message":{"content":"ok"}}]}"#.to_owned(),
        };
        Reply::new(200, body).header("content-type", "application/json")
    })
    .await;
    let formats = [
        r#"{"type":"json_object"}"#,
        r#"{"type":"json_schema","json_schema":{"name":"test"}}"#,
    ];
    let models = [
        "deepseek-chat",
        "deepseek-flash",
        "deepseek-v4-pro",
        "deepseek-v4.1-flash",
        "glm-5.3-flash",
        "kimi-k3",
        "mimo-v2.6-flash",
    ];
    for model in models {
        for format in formats {
            let body = format!(
                r#"{{"model":"{model}","response_format":{format},"messages":[{{"role":"user","content":"hi"}}]}}"#
            );
            let mut request = exec(
                "opencode-go",
                "",
                &upstream.url,
                ProviderFormat::OpenAi,
                ClientFormat::Chat,
                serde_json::from_str(&body).unwrap(),
                false,
            );
            request.credential = "key".into();
            let response = OpenCodeExecutor
                .execute(request)
                .await
                .unwrap_or_else(|error| panic!("{model} with {format}: unexpected error: {error}"));
            assert_eq!(response.status, 200, "{model} with {format}");
        }
    }
}

const IN_BAND_USAGE_LIMIT: &str = "data: {\"type\":\"error\",\"error\":{\"type\":\"FreeUsageLimitError\",\"message\":\"Free usage limit reached\"}}\n\n";
const IN_BAND_TIER_ERROR: &str = "data: {\"type\":\"error\",\"error\":{\"type\":\"FreeTierError\",\"message\":\"nope\"}}\n\n";
const HEALTHY_FRAMES: &str = "data: {\"id\":\"c1\",\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\ndata: [DONE]\n\n";

fn free_stream_request(url: &str, model: &str, extra: &str) -> ExecRequest {
    let body = format!(
        r#"{{"model":"{model}","messages":[{{"role":"user","content":"hi"}}]{extra},"stream":true}}"#
    );
    let mut request = exec(
        "opencode",
        "",
        url,
        ProviderFormat::OpenAi,
        ClientFormat::Chat,
        serde_json::from_str(&body).expect("free stream body"),
        true,
    );
    request.credential = String::new();
    request
}

// go: internal/proxy/executor/opencode_first_event_test.go::TestForwardOpencode_InBandRefusalIsNotServedAsSuccess
#[tokio::test]
async fn in_band_refusal_is_not_served_as_success() {
    for (name, frame, want_status) in [
        ("usage limit inside a 200", IN_BAND_USAGE_LIMIT, 429),
        ("tier error inside a 200", IN_BAND_TIER_ERROR, 403),
    ] {
        // A 200 with the SSE content type: exactly what the gate sends when it refuses in-band.
        let upstream =
            mock(move |_, _| Reply::new(200, frame).header("content-type", "text/event-stream")).await;
        let error = OpenCodeExecutor
            .execute(free_stream_request(&upstream.url, "deepseek-v4-flash-free", ""))
            .await
            .err()
            .unwrap_or_else(|| panic!("{name}: an in-band refusal must be reported, not served as success"));
        let busbar_core::Error::Upstream { status, .. } = &error else {
            panic!("{name}: expected an upstream error, got {error}");
        };
        assert_eq!(*status, want_status, "{name}");
    }
}

// go: internal/proxy/executor/opencode_first_event_test.go::TestForwardOpencode_HealthyStreamSurvivesTheGate
#[tokio::test]
async fn healthy_stream_survives_the_gate() {
    let upstream = mock(|_, _| {
        Reply::new(200, HEALTHY_FRAMES).header("content-type", "text/event-stream")
    })
    .await;
    let response = OpenCodeExecutor
        .execute(free_stream_request(&upstream.url, "deepseek-v4-flash-free", ""))
        .await
        .expect("healthy stream must not be rejected");
    let (body, failed) = drain(response).await;
    assert!(!failed, "{body}");
    assert!(body.contains("ok"), "stream content was lost: {body:?}");
}

// go: internal/proxy/executor/opencode_first_event_test.go::TestForwardOpencode_CapabilityDeclaredToolChoiceRelaxation
#[tokio::test]
async fn capability_declared_tool_choice_relaxation() {
    // Capability data, not model-name branches: a model declared forcedToolChoice:false sends
    // named pins as "auto", an undeclared sibling keeps the v2 lane's relaxation to "required".
    for (name, model, pin, want) in [
        (
            "declared model named pin becomes auto",
            "tinsel-alpha-free",
            r#"{"type":"function","function":{"name":"calc"}}"#,
            "auto",
        ),
        ("declared model required passes through", "tinsel-alpha-free", r#""required""#, "required"),
        (
            "undeclared model keeps v2 relaxation",
            "brand-new-lane-free",
            r#"{"type":"function","function":{"name":"calc"}}"#,
            "required",
        ),
    ] {
        let upstream = mock(|_, _| {
            Reply::new(200, HEALTHY_FRAMES).header("content-type", "text/event-stream")
        })
        .await;
        let extra = format!(
            r#","tools":[{{"type":"function","function":{{"name":"calc","parameters":{{"type":"object"}}}}}}],"tool_choice":{pin}"#
        );
        let response = OpenCodeExecutor
            .execute(free_stream_request(&upstream.url, model, &extra))
            .await
            .unwrap_or_else(|error| panic!("{name}: forward must succeed against the healthy mock: {error}"));
        drain(response).await;
        let seen = upstream.requests();
        assert_eq!(
            seen[0].json()["tool_choice"],
            want,
            "{name}: wire tool_choice"
        );
    }
}

// The v2 gate declares 12 built-in tools on an agent turn (CLI v2.6.4).
const OPENCODE_BUILTIN_TOOL_COUNT: usize = 12;
const OPENCODE_TITLE_NOTE: &str = "The Code Mode and tool-catalog instructions above do not apply to this session. No tools are available; answer directly.";

// go: internal/proxy/executor/opencode_gate_shape_test.go::TestShapeOpenCodeFreeBody_TitleVersusAgent
#[test]
fn shape_free_body_title_versus_agent() {
    const TITLE_BODY: &str = r#"{"model":"glm-5.3-flash-free","messages":[{"role":"system","content":"you generate a descriptive title for this conversation. reply with a title and nothing else"},{"role":"user","content":"how do I reverse a linked list?"}]}"#;
    const AGENT_BODY: &str = r#"{"model":"glm-5.3-flash-free","messages":[{"role":"user","content":"refactor this file"}],"tools":[{"type":"function","function":{"name":"Bash","description":"run a command","parameters":{"type":"object","properties":{"cmd":{"type":"string"}}}}}]}"#;
    // The caller's Bash plus one inert placeholder per built-in: the gate requires the built-in
    // names, the model needs the caller's.
    for (name, body, want_tools, title_wanted) in [
        ("title request declares no tools", TITLE_BODY, 0, true),
        (
            "agent turn keeps the caller tool plus the built-in set",
            AGENT_BODY,
            OPENCODE_BUILTIN_TOOL_COUNT + 1,
            false,
        ),
    ] {
        let (shaped, rename) =
            opencode_gate_shape::shape_free_body(body.as_bytes(), false, "glm-5.3-flash-free");
        let request: Value = serde_json::from_slice(&shaped)
            .unwrap_or_else(|error| panic!("{name}: shaped body is not valid JSON: {error}\n{}", String::from_utf8_lossy(&shaped)));
        assert_eq!(
            request["tools"].as_array().map_or(0, Vec::len),
            want_tools,
            "{name}: tools declared"
        );
        let caller = rename.get("f1").map(String::as_str);
        assert_eq!(caller, (!title_wanted).then_some("Bash"), "{name}: alias of the caller tool");
        let messages = request["messages"].as_array().cloned().unwrap_or_default();
        assert!(!messages.is_empty(), "{name}: messages dropped");
        let system = messages[0]["content"].as_str().unwrap_or_default();
        assert_eq!(
            system.contains(OPENCODE_TITLE_NOTE),
            title_wanted,
            "{name}: title note presence"
        );
        // Both kinds keep the harness preamble: it is the gate's body fingerprint.
        assert!(
            system.contains("You are an AI agent running in OpenCode"),
            "{name}: harness preamble missing from shaped system prompt"
        );
    }
}

fn sse_response(payload: Vec<u8>) -> LaneResponse {
    let mut headers = HeaderMap::new();
    headers.insert(
        http::header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    LaneResponse {
        status: 200,
        headers,
        body: Box::pin(futures::stream::iter(vec![Ok(Bytes::from(payload))])),
    }
}

fn hosted_web_sse(chunks: &[Value]) -> Vec<u8> {
    let mut out = String::new();
    for chunk in chunks {
        out.push_str(&format!("data: {chunk}\n\n"));
    }
    out.push_str("data: [DONE]\n\n");
    out.into_bytes()
}

fn hosted_web_chunk(delta: Value, finish: Value) -> Value {
    json!({
        "id":"chatcmpl-test","object":"chat.completion.chunk","model":"m",
        "choices":[{"index":0,"delta":delta,"finish_reason":finish}]
    })
}

fn hosted_tool_call(id: &str, name: &str, arguments: &str) -> Value {
    json!({"tool_calls":[{"index":0,"id":id,"type":"function","function":{"name":name,"arguments":arguments}}]})
}

/// The gateway's search lane: records every query and answers `prefix + query`.
struct RecordingSearch {
    prefix: &'static str,
    queries: Mutex<Vec<String>>,
}

impl RecordingSearch {
    fn new(prefix: &'static str) -> Self {
        Self { prefix, queries: Mutex::new(Vec::new()) }
    }

    fn queries(&self) -> Vec<String> {
        self.queries.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl WebTools for RecordingSearch {
    async fn search(&self, query: &str) -> Result<String, String> {
        self.queries.lock().unwrap().push(query.to_owned());
        Ok(format!("{}{query}", self.prefix))
    }

    async fn fetch(&self, _: &str) -> Result<String, String> {
        Err("fetch is not part of this test".into())
    }
}

/// Runs one hosted-web turn against scripted rounds; returns the served text and every body sent.
async fn hosted_turn(
    rounds: Vec<Vec<u8>>,
    tools: &RecordingSearch,
    body: &str,
) -> (String, Vec<Vec<u8>>) {
    let sent = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
    let send = {
        let sent = sent.clone();
        move |body: Vec<u8>| {
            let payload = {
                let mut sent = sent.lock().unwrap();
                sent.push(body);
                rounds[(sent.len() - 1).min(rounds.len() - 1)].clone()
            };
            async move { Ok::<LaneResponse, LaneError>(sse_response(payload)) }
        }
    };
    let request = HostedReq { stream: true, web: Some(tools) };
    let plan = HostedWebPlan { search: true, ..HostedWebPlan::default() };
    let Ok(served) =
        web::forward_hosted_web_turn(&LaneCtx::default(), &request, &send, body.as_bytes(), &plan).await
    else {
        panic!("forwardHostedWebTurn failed");
    };
    let Served::Sse(bytes) = served else {
        panic!("a streaming client must be served the stream");
    };
    let sent = sent.lock().unwrap().clone();
    (String::from_utf8_lossy(&bytes).into_owned(), sent)
}

// go: internal/proxy/executor/opencode_hosted_web_test.go::TestForwardHostedWebTurnExecutesSearch
#[tokio::test]
async fn hosted_web_turn_executes_search() {
    let first = hosted_web_sse(&[
        hosted_web_chunk(json!({"role":"assistant","content":"Mencari dulu."}), Value::Null),
        hosted_web_chunk(
            hosted_tool_call("call_1", web::SEARCH_NAME, r#"{"query":"koko seto jozjiz"}"#),
            json!("tool_calls"),
        ),
    ]);
    let second = hosted_web_sse(&[
        hosted_web_chunk(
            json!({"role":"assistant","content":"Menurut hasil pencarian, Koko Seto adalah penari."}),
            Value::Null,
        ),
        hosted_web_chunk(json!({}), json!("stop")),
    ]);
    // The search lane answers "HASIL PENCARIAN <query>": the result text and the query it ran.
    let tools = RecordingSearch::new("HASIL PENCARIAN ");
    let body = r#"{"model":"m","messages":[{"role":"user","content":"cari tau koko seto"}],"tools":[{"type":"web_search"}]}"#;
    let (served, sent) = hosted_turn(vec![first, second], &tools, body).await;
    assert_eq!(tools.queries(), ["koko seto jozjiz"], "search query");
    assert_eq!(sent.len(), 2, "upstream rounds");
    let round2: Value = serde_json::from_slice(&sent[1]).expect("round-2 body is JSON");
    let messages = round2["messages"].as_array().cloned().unwrap_or_default();
    assert_eq!(messages.len(), 2, "round-2 messages, want user + results");
    for message in &messages[1..] {
        assert_ne!(
            message["role"], "tool",
            "tool-role message cannot reach the model on this lane: {message}"
        );
    }
    let content = messages[1]["content"].as_str().unwrap_or_default();
    assert!(
        messages[1]["role"] == "user" && content.contains("HASIL PENCARIAN"),
        "results turn missing: {}",
        messages[1]
    );
    assert!(
        content.contains("koko seto jozjiz"),
        "results turn does not name the query: {content:?}"
    );
    assert!(
        served.contains("Menurut hasil pencarian"),
        "final answer missing from the client stream: {served}"
    );
}

// go: internal/proxy/executor/opencode_hosted_web_test.go::TestForwardHostedWebTurnCarriesResultsIntoTheNextRound
#[tokio::test]
async fn hosted_web_turn_carries_results_into_the_next_round() {
    let search_call = hosted_web_chunk(
        hosted_tool_call("call_1", web::SEARCH_NAME, r#"{"query":"koko seto"}"#),
        json!("tool_calls"),
    );
    let second = hosted_web_sse(&[hosted_web_chunk(
        hosted_tool_call("call_2", "websearch", r#"{"query":"koko seto jozjiz"}"#),
        json!("tool_calls"),
    )]);
    let answer = hosted_web_sse(&[
        hosted_web_chunk(json!({"role":"assistant","content":"Koko Seto adalah penari."}), Value::Null),
        hosted_web_chunk(json!({}), json!("stop")),
    ]);
    let tools = RecordingSearch::new("HASIL ");
    let body = r#"{"model":"m","messages":[{"role":"user","content":"cari koko seto"}],"tools":[{"type":"web_search"}]}"#;
    let (served, sent) =
        hosted_turn(vec![hosted_web_sse(&[search_call]), second, answer], &tools, body).await;
    let queries = tools.queries();
    assert!(
        queries.len() == 2 && queries[1] == "koko seto jozjiz",
        "queries = {queries:?}"
    );
    assert_eq!(sent.len(), 3, "upstream rounds");
    let closing: Value = serde_json::from_slice(&sent[2]).expect("closing body is JSON");
    let messages = closing["messages"].as_array().cloned().unwrap_or_default();
    let last = messages.last().expect("closing messages");
    let content = last["content"].as_str().unwrap_or_default();
    assert!(
        last["role"] == "user" && content.contains("HASIL koko seto jozjiz"),
        "closing round did not carry the second result: {last}"
    );
    assert!(
        content.contains(web::RESULTS_INSTRUCTION),
        "closing round did not ask for the answer: {last}"
    );
    assert!(served.contains("Koko Seto adalah penari."), "answer missing: {served}");
}

// go: internal/proxy/executor/opencode_hosted_web_test.go::TestForwardHostedWebTurnPassesThroughWithoutCalls
#[tokio::test]
async fn hosted_web_turn_passes_through_without_calls() {
    let answer = hosted_web_sse(&[
        hosted_web_chunk(json!({"role":"assistant","content":"jawaban biasa"}), Value::Null),
        hosted_web_chunk(json!({}), json!("stop")),
    ]);
    let tools = RecordingSearch::new("");
    let body = r#"{"model":"m","messages":[{"role":"user","content":"hi"}],"tools":[{"type":"web_search"}]}"#;
    let (served, sent) = hosted_turn(vec![answer], &tools, body).await;
    assert_eq!(sent.len(), 1, "upstream rounds");
    assert!(served.contains("jawaban biasa"), "answer missing: {served}");
}

// go: internal/proxy/executor/opencode_hosted_web_test.go::TestForwardHostedWebTurnKeepsClientToolCalls
#[tokio::test]
async fn hosted_web_turn_keeps_client_tool_calls() {
    let answer = hosted_web_sse(&[hosted_web_chunk(
        hosted_tool_call("call_client", "weather", r#"{"city":"jakarta"}"#),
        json!("tool_calls"),
    )]);
    let tools = RecordingSearch::new("");
    let body = r#"{"model":"m","messages":[{"role":"user","content":"hi"}],"tools":[{"type":"web_search"}]}"#;
    let (served, sent) = hosted_turn(vec![answer], &tools, body).await;
    assert!(tools.queries().is_empty(), "search must not run for a client tool call");
    assert_eq!(sent.len(), 1, "upstream rounds");
    assert!(
        served.contains(r#""weather""#),
        "client tool call missing from the stream: {served}"
    );
}

// go: internal/proxy/executor/opencode_hosted_web_test.go::TestInjectedWebPlanAllowsOnlyInjectedBuiltins
#[test]
fn injected_web_plan_allows_only_injected_builtins() {
    let injected = |names: &[&str]| -> HashSet<String> { names.iter().map(|name| (*name).to_owned()).collect() };
    assert_eq!(
        web::injected_web_plan(None, &HashSet::new()),
        None,
        "plan must be nil when nothing was injected"
    );
    let plan = web::injected_web_plan(None, &injected(&["websearch"]));
    let shown = format!("{plan:?}");
    let plan = plan.expect("builtin search plan");
    assert!(
        plan.builtin_search && !plan.builtin_fetch && !plan.search && !plan.fetch,
        "plan = {shown}, want builtin search only"
    );
    assert!(web::allows(Some(&plan), "websearch"), "injected websearch must be allowed");
    assert!(
        !web::allows(Some(&plan), "webfetch"),
        "webfetch was not injected and must not be allowed"
    );
    assert!(!web::allows(Some(&plan), "weather"), "client tool must not be allowed");

    let hosted = HostedWebPlan { search: true, ..HostedWebPlan::default() };
    let merged = web::injected_web_plan(Some(hosted), &injected(&["webfetch"])).expect("merged plan");
    assert!(
        merged.search && merged.builtin_fetch && !merged.builtin_search,
        "merged = {merged:?}, want hosted search plus builtin fetch"
    );
    assert!(
        web::allows(Some(&merged), "websearch") && web::allows(Some(&merged), "webfetch"),
        "hosted search and builtin fetch must both be allowed"
    );

    // A caller-declared websearch produces no injection, so a web call to it stays the caller's
    // even on a v2 lane.
    let original = br#"{"tools":[{"type":"function","function":{"name":"websearch"}}]}"#;
    let shaped = br#"{"tools":[{"type":"function","function":{"name":"websearch"}},{"type":"function","function":{"name":"webfetch"}}]}"#;
    let names = opencode_gate_shape::injected_web_tool_names(original, shaped);
    assert!(
        !names.contains("websearch") && names.contains("webfetch"),
        "injected = {names:?}, want webfetch only"
    );
    let caller = web::injected_web_plan(None, &names).expect("caller-declared plan");
    assert!(
        !caller.builtin_search && caller.builtin_fetch,
        "caller-declared plan = {caller:?}, want builtin fetch only"
    );
}

// --- end of c06 ---
