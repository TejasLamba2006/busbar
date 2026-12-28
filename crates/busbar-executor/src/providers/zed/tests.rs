//! Ports of the Go `zed*_test.go` unit tests.

use busbar_core::Error;
use serde_json::{Value, json};

use super::auth::{Creds, LLM_TOKENS_PATH, llm_token, token_expiry};
use super::model::{Wire, fetch_models, resolve_wire_model, wire_provider};
use super::net::Net;
use super::request::{
    body_is_claude, build_completion_body, claude_provider_request, google_provider_request,
};
use super::response::{aggregate_claude_sse, aggregate_gemini_sse, responses_json_to_chat};
use super::stream::{looks_like_jsonl, read_all_framed, unwrap_line};
use super::test_server::{Probe, Reply, jwt};

const BLOB: &str = r#"{"version":2,"id":"client_token_abc","token":"secret-token"}"#;

const CLAUDE_SSE: &str = r#"event: message_start
data: {"type":"message_start","message":{"id":"msg_zed","type":"message","role":"assistant","model":"claude-haiku-5-5","content":[],"usage":{"input_tokens":7,"output_tokens":1}}}

data: {"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}

data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hello from Zed"}}

data: {"type":"content_block_stop","index":0}

data: {"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":4}}

data: {"type":"message_stop"}

"#;

const CHAT_BODY: &str = r#"{"model":"claude-haiku-5-5","stream":true,"max_tokens":64,
 "messages":[{"role":"system","content":"be brief"},{"role":"user","content":"hi"}]}"#;

fn wire(provider: &str, model: &str) -> Wire {
    Wire {
        provider: provider.into(),
        model: model.into(),
    }
}

fn envelope(body: &str, wire: &Wire, thread: &str) -> Value {
    let built = build_completion_body(body.as_bytes(), wire, thread, "", false).unwrap();
    serde_json::from_slice(&built).unwrap()
}

// go: internal/providers/zed_test.go::TestZedAuthHeader
#[test]
fn go_zed_auth_header() {
    let creds = Creds {
        access_token: BLOB.into(),
        user_id: "493663".into(),
        ..Creds::default()
    };
    assert_eq!(creds.auth_header(), format!("493663 {BLOB}"));
}

// go: internal/providers/zed_test.go::TestZedWireProvider
// go: internal/proxy/executor/zed_google_test.go::TestZedWireProviderGoogle
#[test]
fn go_zed_wire_provider() {
    for (model, want) in [
        ("claude-haiku-5-5", "anthropic"),
        ("claude-sonnet-5-5", "anthropic"),
        ("CLAUDE-SONNET-4-5", "anthropic"),
        ("gpt-5.6-luna", "open_ai"),
        ("gpt-6.1-sol", "open_ai"),
        ("o3-mini", "open_ai"),
        ("grok-4", "x_ai"),
        ("grok-4.7-fast", "x_ai"),
        ("gemini-3.8-flash", "google"),
        ("unknown-model", ""),
    ] {
        assert_eq!(wire_provider(model), want, "{model}");
    }
}

// go: internal/providers/zed_test.go::TestZedTokenExpiry
#[test]
fn go_zed_token_expiry_provider_cases() {
    let now = 1_700_000_000;
    assert_eq!(token_expiry(&jwt(now + 600), now), now + 600);
    assert_eq!(token_expiry("not-a-jwt", now), now + 30 * 60);
    let expired = token_expiry(&jwt(now - 3600), now);
    assert!(
        expired > now && expired <= now + 60,
        "expired token expiry {expired}"
    );
}

// go: internal/proxy/executor/zed_test.go::TestZedTokenExpiry
#[test]
fn go_zed_token_expiry_executor_cases() {
    use base64::Engine;
    let now = 1_700_000_000;
    let future = now + 7200;
    assert_eq!(token_expiry(&jwt(future), now), future);
    assert_eq!(token_expiry("not-a-jwt", now), now + 30 * 60);
    // A padded base64url payload decodes too.
    let payload = serde_json::to_vec(&json!({"exp": future, "x": 1})).unwrap();
    let padded = format!(
        "hdr.{}.sig",
        base64::engine::general_purpose::URL_SAFE.encode(payload)
    );
    assert_eq!(token_expiry(&padded, now), future);
}

// go: internal/providers/zed_test.go::TestZedLLMTokenExchange
#[tokio::test]
async fn go_zed_llm_token_exchange() {
    let probe = Probe::start(|_| Reply::status(200, "{}")).await;
    let creds = Creds {
        access_token: BLOB.into(),
        user_id: "493663".into(),
        organization_id: "org_01km17g87057pgmpyaftmtcd3w".into(),
        system_id: "3dee12f7-2647-471c-b09b-276a96e9896b".into(),
    };
    let net = Net::with(probe.base.clone(), None, true);
    let token = match llm_token(&net, &creds, None).await {
        Ok(token) => token,
        Err(error) => panic!("llm_token: {error:?}"),
    };
    assert!(!token.is_empty());
    probe.seen(|seen| {
        assert_eq!(seen.token_method, "POST");
        assert_eq!(seen.token_auth, format!("493663 {BLOB}"));
        assert_eq!(seen.token_system, creds.system_id);
        assert_eq!(seen.token_body["organization_id"], creds.organization_id);
    });
    assert_eq!(LLM_TOKENS_PATH, "/client/llm_tokens");
}

// go: internal/providers/zed_test.go::TestZedFetchModels
#[tokio::test]
async fn go_zed_fetch_models() {
    let models = r#"{"models":[
        {"provider":"anthropic","id":"claude-haiku-5-5","display_name":"Claude Haiku 5.5",
         "max_token_count":1000000,"max_output_tokens":128000,"supports_tools":true,
         "supports_images":true,"supports_thinking":true,"is_latest":false,"is_disabled":false,
         "supported_effort_levels":[{"name":"Low","value":"low"},{"name":"High","value":"high"}]},
        {"provider":"open_ai","id":"gpt-5.6-luna","max_token_count":400000,
         "max_output_tokens":64000,"is_disabled":true}
    ]}"#;
    let probe = Probe::start_with(|_| Reply::status(200, "{}"), Some(models), None).await;
    let creds = Creds {
        access_token: "raw-token".into(),
        user_id: "493663".into(),
        organization_id: "org_1".into(),
        ..Creds::default()
    };
    let net = Net::with(probe.base.clone(), None, true);
    let catalog = fetch_models(&net, &creds).await.unwrap();
    assert_eq!(catalog.len(), 2);
    // The model list is behind the LLM token, not the account token.
    probe.seen(|seen| assert!(seen.models_auth.starts_with("Bearer ")));
    let first = &catalog[0];
    assert_eq!(
        (first.id.as_str(), first.provider.as_str()),
        ("claude-haiku-5-5", "anthropic")
    );
    assert_eq!(
        (first.max_token_count, first.max_output_tokens),
        (1_000_000, 128_000)
    );
    assert!(first.supports_thinking && first.supports_tools && first.supports_images);
    assert_eq!(first.effort_levels, ["low", "high"]);
}

// go: internal/providers/zed_caps_test.go::TestZedFetchModelsCarriesEveryStatedField
#[tokio::test]
async fn go_zed_fetch_models_carries_every_stated_field() {
    let models = r#"{"models":[{
        "provider":"anthropic","id":"claude-sonnet-5-5","display_name":"Claude Sonnet 5.5",
        "is_latest":true,"max_token_count":1000000,"max_token_count_in_max_mode":2000000,
        "max_output_tokens":128000,"supports_tools":true,"supports_images":true,
        "supports_thinking":true,"supports_disabling_thinking":false,
        "supports_parallel_tool_calls":true,"supports_streaming_tools":true,
        "supports_server_side_compaction":true,"supports_max_mode":true,"supports_fast_mode":true,
        "is_disabled":false,
        "supported_effort_levels":[{"name":"Low","value":"low"},{"name":"High","value":"high","is_default":true},{"name":"Max","value":"max"}]
    }]}"#;
    let probe = Probe::start_with(|_| Reply::status(200, "{}"), Some(models), None).await;
    let creds = Creds {
        access_token: "blob".into(),
        user_id: "493663".into(),
        organization_id: "org_1".into(),
        ..Creds::default()
    };
    let net = Net::with(probe.base.clone(), None, true);
    let fetched = fetch_models(&net, &creds).await.unwrap();
    assert_eq!(fetched.len(), 1);
    let m = &fetched[0];
    assert_eq!(m.max_token_count, 1_000_000);
    assert_eq!(m.max_output_tokens, 128_000);
    assert_eq!(m.max_token_count_in_max_mode, Some(2_000_000));
    assert!(m.supports_images);
    assert!(!m.supports_disabling_thinking);
    assert!(m.supports_parallel_tool_calls);
    assert!(m.supports_streaming_tools);
    assert!(m.supports_server_side_compaction);
    assert!(m.supports_max_mode);
    assert!(m.supports_fast_mode);
    assert_eq!(m.effort_default, "high");
    assert_eq!(m.effort_levels, ["low", "high", "max"]);
}

// go: internal/proxy/executor/zed_test.go::TestBuildZedCompletionBodyAnthropic
#[test]
fn go_build_zed_completion_body_anthropic() {
    let envelope = envelope(
        CHAT_BODY,
        &wire("anthropic", "claude-haiku-5-5"),
        "thread-1",
    );
    assert_eq!(envelope["provider"], "anthropic");
    assert_eq!(envelope["model"], "claude-haiku-5-5");
    assert_eq!(envelope["thread_id"], "thread-1");
    let inner = &envelope["provider_request"];
    assert_eq!(inner["model"], "claude-haiku-5-5");
    assert_eq!(inner["stream"], true);
    assert!(inner["max_tokens"].as_i64().unwrap() > 0);
    // The system turn is hoisted out of messages, as the Messages API requires.
    assert!(
        inner["system"].to_string().contains("be brief"),
        "{}",
        inner["system"]
    );
    let block = &inner["messages"][0]["content"][0];
    assert_eq!(block["type"], "text");
    assert_eq!(block["text"], "hi");
}

// go: internal/proxy/executor/zed_test.go::TestBuildZedCompletionBodyAnthropic_StripsTemperature
#[test]
fn go_build_zed_completion_body_anthropic_strips_temperature() {
    let body = r#"{"model":"claude-haiku-5-5","stream":true,"max_tokens":64,"temperature":0.7,
     "messages":[{"role":"user","content":"hi"}]}"#;
    let envelope = envelope(body, &wire("anthropic", "claude-haiku-5-5"), "");
    assert!(envelope["provider_request"].get("temperature").is_none());
}

// go: internal/proxy/executor/zed_test.go::TestBuildZedCompletionBodyOpenAI
#[test]
fn go_build_zed_completion_body_openai() {
    let body = r#"{"model":"gpt-5.6-luna","max_completion_tokens":128,
     "messages":[{"role":"user","content":"hi there"},
                 {"role":"assistant","content":"sure","tool_calls":[{"id":"call_1","type":"function","function":{"name":"lookup","arguments":"{\"q\":1}"}}]},
                 {"role":"tool","tool_call_id":"call_1","content":"42"}],
     "tools":[{"type":"function","function":{"name":"lookup","description":"d","parameters":{"type":"object"}}}]}"#;
    let envelope = envelope(body, &wire("open_ai", "gpt-5.6-luna"), "");
    assert_eq!(envelope["provider"], "open_ai");
    assert!(envelope.get("thread_id").is_none());
    let inner = &envelope["provider_request"];
    assert_eq!(inner["max_output_tokens"], 128);
    let items = inner["input"].as_array().unwrap();
    assert_eq!(items[0]["type"], "message");
    assert_eq!(items[0]["role"], "user");
    assert_eq!(items[0]["content"][0]["type"], "input_text");
    assert_eq!(items[0]["content"][0]["text"], "hi there");
    assert!(items.iter().any(|item| item["type"] == "function_call"
        && item["call_id"] == "call_1"
        && item["name"] == "lookup"));
    assert!(
        items
            .iter()
            .any(|item| item["type"] == "function_call_output" && item["call_id"] == "call_1")
    );
    let tools = inner["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(
        (tools[0]["name"].as_str(), tools[0]["type"].as_str()),
        (Some("lookup"), Some("function"))
    );
}

// go: internal/proxy/executor/zed_test.go::TestBuildZedCompletionBodyOpenAIToolsParity
#[test]
fn go_build_zed_completion_body_openai_tools_parity() {
    let long = "x".repeat(80);
    let body = json!({"model":"gpt-5.6-luna","messages":[
        {"role":"system","content":"be brief"},
        {"role":"user","content":"look it up"},
        {"role":"assistant","tool_calls":[{"id":long,"type":"function","function":{"name":"lookup","arguments":"{\"q\":1}"}}]},
        {"role":"tool","tool_call_id":long,"content":"42"}],
        "tools":[{"type":"function","function":{"name":"lookup","description":"d","parameters":{"type":"object"}}}]});
    let envelope = envelope(&body.to_string(), &wire("open_ai", "gpt-5.6-luna"), "");
    let inner = &envelope["provider_request"];
    assert_eq!(inner["store"], false);
    assert_eq!(inner["instructions"], "be brief");
    let (mut saw_call, mut saw_output) = (false, false);
    for item in inner["input"].as_array().unwrap() {
        let kind = item["type"].as_str().unwrap_or_default();
        if kind == "function_call" || kind == "function_call_output" {
            let id = item["call_id"].as_str().unwrap();
            assert!(
                !id.is_empty() && id.len() <= 64,
                "{kind} call_id len {}",
                id.len()
            );
            saw_call |= kind == "function_call";
            saw_output |= kind == "function_call_output";
        }
    }
    assert!(saw_call && saw_output);
    let parameters = &inner["tools"][0]["parameters"];
    assert_eq!(parameters["type"], "object");
    assert_eq!(parameters["properties"], json!({}));
}

// go: internal/proxy/executor/zed_test.go::TestBuildZedCompletionBodyXAI
#[test]
fn go_build_zed_completion_body_xai() {
    let body = r#"{"model":"grok-4","messages":[{"role":"user","content":"hi"}],"stream":false}"#;
    let envelope = envelope(body, &wire("x_ai", "grok-4"), "");
    assert_eq!(
        (envelope["provider"].as_str(), envelope["model"].as_str()),
        (Some("x_ai"), Some("grok-4"))
    );
    assert_eq!(envelope["provider_request"]["stream"], true);
    assert_eq!(envelope["provider_request"]["model"], "grok-4");
}

// go: internal/proxy/executor/wire_body_determinism_test.go::TestWireBodiesAreDeterministic
#[test]
fn zed_wire_body_serialization_is_deterministic() {
    let body = br#"{
        "model":"claude-haiku-5-5",
        "messages":[{"role":"user","content":"hi"}],
        "max_tokens":100
    }"#;
    let wire = wire("anthropic", "claude-haiku-5-5");
    let first = build_completion_body(body, &wire, "thread-1", "", false).unwrap();
    assert!(first.windows(b"\"provider_request\"".len()).any(|window| window == b"\"provider_request\""));
    for _ in 1..20 {
        let current = build_completion_body(body, &wire, "thread-1", "", false).unwrap();
        assert_eq!(current, first, "identical Zed requests serialized differently");
    }
}

#[test]
fn build_zed_completion_body_refuses_what_it_cannot_wrap() {
    let bad = |body: &str, wire: &Wire| build_completion_body(body.as_bytes(), wire, "", "", false);
    assert!(bad("  ", &wire("anthropic", "m")).is_err());
    assert!(bad("{}", &wire("", "m")).is_err());
    assert!(bad("{}", &wire("mystery", "m")).is_err());
}

// go: internal/proxy/executor/zed_test.go::TestZedAggregateClaudeSSE
#[test]
fn go_zed_aggregate_claude_sse() {
    let message = aggregate_claude_sse(CLAUDE_SSE.as_bytes()).unwrap();
    assert_eq!(message["type"], "message");
    assert_eq!(message["stop_reason"], "end_turn");
    let content = message["content"].as_array().unwrap();
    assert_eq!(content.len(), 1);
    assert_eq!(content[0]["text"], "Hello from Zed");
    assert!(message["usage"].is_object());
    assert_eq!(message["usage"]["input_tokens"], 7);
    assert_eq!(message["usage"]["output_tokens"], 4);
}

#[test]
fn aggregate_claude_sse_builds_tool_input_and_reports_error_events() {
    let stream = concat!(
        "data: {\"type\":\"message_start\",\"message\":{\"id\":\"m\",\"model\":\"c\"}}\n\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"ls\",\"input\":{}}}\n\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"a\\\":\"}}\n\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"1}\"}}\n\n",
        "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
    );
    let message = aggregate_claude_sse(stream.as_bytes()).unwrap();
    assert_eq!(message["content"][0]["input"], json!({"a": 1}));
    let failed = "data: {\"type\":\"error\",\"error\":{\"message\":\"Overloaded\"}}\n\n";
    match aggregate_claude_sse(failed.as_bytes()) {
        Err(Error::Upstream { status: 502, body }) => assert!(body.contains("Overloaded")),
        other => panic!("{other:?}"),
    }
    assert!(aggregate_claude_sse(b"").is_err());
}

// go: internal/proxy/executor/zed_test.go::TestZedResponsesJSONToChat
#[test]
fn go_zed_responses_json_to_chat() {
    let raw: Value = serde_json::from_str(
        r#"{"id":"resp_1","model":"gpt-5.6-luna","status":"completed",
         "output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"done"}]},
                   {"type":"function_call","call_id":"call_9","name":"lookup","arguments":"{}"}],
         "usage":{"input_tokens":11,"output_tokens":3,"total_tokens":14}}"#,
    )
    .unwrap();
    let completion = responses_json_to_chat(&raw);
    let choice = &completion["choices"][0];
    assert_eq!(choice["finish_reason"], "tool_calls");
    assert_eq!(choice["message"]["content"], "done");
    let call = &choice["message"]["tool_calls"][0];
    assert_eq!(
        (call["function"]["name"].as_str(), call["id"].as_str()),
        (Some("lookup"), Some("call_9"))
    );
    assert_eq!(completion["usage"]["prompt_tokens"], 11);
    assert_eq!(completion["usage"]["completion_tokens"], 3);
}

// go: internal/proxy/executor/zed_test.go::TestResolveZedWireModelCatalog
#[tokio::test]
async fn go_resolve_zed_wire_model_catalog() {
    let models = r#"{"models":[{"id":"mystery-model","provider":"x_ai","is_disabled":false}]}"#;
    let probe = Probe::start_with(|_| Reply::status(200, "{}"), Some(models), None).await;
    let creds = Creds {
        access_token: "cat-token".into(),
        user_id: "cat-user".into(),
        organization_id: "cat-org".into(),
        ..Creds::default()
    };
    let net = Net::with(probe.base.clone(), None, true);
    let resolved = resolve_wire_model(&net, &creds, "mystery-model").await;
    assert_eq!(resolved, wire("x_ai", "mystery-model"));
    // A second call is answered from the bounded cache, not another fetch.
    assert_eq!(
        resolve_wire_model(&net, &creds, "mystery-model")
            .await
            .provider,
        "x_ai"
    );
    probe.seen(|seen| assert_eq!(seen.models_calls, 1));
    // The catalogue omits the id: the prefix table answers.
    assert_eq!(
        resolve_wire_model(&net, &creds, "claude-haiku-5-5")
            .await
            .provider,
        "anthropic"
    );
}

// go: internal/proxy/executor/zed_stream_test.go::TestZedJSONLToSSE
#[test]
fn go_zed_jsonl_to_sse() {
    let input = [
        r#"{"type":"message_start","message":{"id":"msg_1"}}"#,
        r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"PONG"}}"#,
        r#"{"type":"message_stop"}"#,
        "",
    ]
    .join("\n");
    let out = String::from_utf8(read_all_framed(input.as_bytes())).unwrap();
    assert_eq!(out.matches("data: ").count(), 3, "{out}");
    for want in [
        "data: {\"type\":\"message_start\"",
        "data: {\"type\":\"content_block_delta\"",
        "data: {\"type\":\"message_stop\"",
    ] {
        assert!(out.contains(want), "missing {want} in\n{out}");
    }
    assert_eq!(out.matches("\n\n").count(), 3, "{out}");
    assert!(out.contains(r#""text":"PONG""#));
}

// go: internal/proxy/executor/zed_stream_test.go::TestZedJSONLToSSEPassesThroughSSE
#[test]
fn go_zed_jsonl_to_sse_passes_through_sse() {
    let out = read_all_framed(b"data: {\"type\":\"ping\"}\n\n");
    assert!(
        out.starts_with(b"data: "),
        "{}",
        String::from_utf8_lossy(&out)
    );
    assert_eq!(out, b"data: {\"type\":\"ping\"}\n\n");
}

// go: internal/proxy/executor/zed_stream_test.go::TestZedJSONLToSSEDropsNonJSONLines
#[test]
fn go_zed_jsonl_to_sse_drops_non_json_lines() {
    let out = String::from_utf8(read_all_framed(b"garbage\n{\"type\":\"ping\"}\n")).unwrap();
    assert!(!out.contains("garbage"));
    assert!(out.contains("data: {\"type\":\"ping\"}"));
}

// go: internal/proxy/executor/zed_stream_test.go::TestZedLooksLikeJSONL
#[test]
fn go_zed_looks_like_jsonl() {
    for (body, want) in [
        ("{\"type\":\"message_start\"}\n{\"type\":\"ping\"}\n", true),
        ("data: {\"type\":\"ping\"}\n\n", false),
        ("event: message_start\ndata: {}\n\n", false),
        ("\n  {\"type\":\"ping\"}\n", true),
        ("", false),
    ] {
        assert_eq!(looks_like_jsonl(body.as_bytes()), want, "{body:?}");
    }
}

// go: internal/proxy/executor/zed_stream_test.go::TestZedJSONLToSSEKeepsBlankPayloadOut
#[test]
fn go_zed_jsonl_to_sse_keeps_blank_payload_out() {
    let out = read_all_framed(b"{\"type\":\"ping\"}\n\n{\"type\":\"message_stop\"}\n");
    assert_eq!(
        out.windows(6).filter(|window| *window == b"data: ").count(),
        2
    );
}

// go: internal/proxy/executor/zed_stream_test.go::TestZedUnwrapLineStatusFrames
#[test]
fn go_zed_unwrap_line_status_frames() {
    let unwrap = |line: &str| String::from_utf8(unwrap_line(line.as_bytes()).unwrap()).unwrap();
    assert_eq!(
        unwrap(r#"{"event":{"type":"message_start"}}"#),
        r#"{"type":"message_start"}"#
    );
    assert_eq!(
        unwrap(r#"{"type":"content_block_delta"}"#),
        r#"{"type":"content_block_delta"}"#
    );
    assert!(
        unwrap(r#"{"status":{"failed":{"message":"quota exceeded"}}}"#)
            .contains("[Zed error] quota exceeded")
    );
    assert_eq!(unwrap(r#"{"status":"stream_ended"}"#), "[DONE]");
    assert_eq!(unwrap(r#"{"status":{"type":"stream_ended"}}"#), "[DONE]");
    assert!(unwrap_line(br#"{"status":{"type":"queued"}}"#).is_none());
}

#[test]
fn framer_emits_a_line_as_soon_as_it_is_complete() {
    let mut framer = super::stream::JsonlFramer::default();
    assert!(framer.push(b"{\"type\":\"pi").unwrap().is_empty());
    assert_eq!(
        framer.push(b"ng\"}\n{\"type\"").unwrap(),
        b"data: {\"type\":\"ping\"}\n\n"
    );
    assert_eq!(framer.push(b":\"stop\"}").unwrap(), b"");
    assert_eq!(framer.finish(), b"data: {\"type\":\"stop\"}\n\n");
}

// go: internal/proxy/executor/zed_google_test.go::TestZedGoogleProviderRequest
#[test]
fn go_zed_google_provider_request() {
    let body = br#"{"model":"gemini-3.8-flash","stream":true,"max_tokens":32,
     "messages":[{"role":"system","content":"be brief"},{"role":"user","content":"hi"}]}"#;
    let request = google_provider_request(body, "gemini-3.8-flash", "").unwrap();
    assert_eq!(request["model"], "gemini-3.8-flash");
    assert!(
        request["contents"][0]["parts"][0].get("text").is_some(),
        "{request:?}"
    );
    assert!(request["generationConfig"].get("maxOutputTokens").is_some());
}

// go: internal/proxy/executor/zed_google_test.go::TestZedGoogleProviderRequestRejectsGarbage
#[test]
fn go_zed_google_provider_request_rejects_garbage() {
    assert!(google_provider_request(b"not json", "gemini-3.8-flash", "").is_err());
}

fn gemini_text(document: &Value) -> &Value {
    &document["candidates"][0]["content"]["parts"][0]["text"]
}

// go: internal/proxy/executor/zed_google_test.go::TestZedAggregateGeminiSSE
#[test]
fn go_zed_aggregate_gemini_sse() {
    let stream = "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"PONG\"}],\"role\":\"model\"}}]}\n\n\
        data: {\"candidates\":[{\"finishReason\":\"STOP\",\"content\":{\"parts\":[]}}],\"usageMetadata\":{\"promptTokenCount\":9,\"candidatesTokenCount\":4}}\n\n";
    let document = aggregate_gemini_sse(stream.as_bytes()).unwrap();
    assert!(document.get("usageMetadata").is_some());
    assert_eq!(gemini_text(&document), "PONG");
}

// go: internal/proxy/executor/zed_google_test.go::TestZedAggregateGeminiSSEConcatenatesParts
#[test]
fn go_zed_aggregate_gemini_sse_concatenates_parts() {
    let stream = "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"PO\"}],\"role\":\"model\"}}]}\n\n\
        data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"NG\"}],\"role\":\"model\"}}]}\n\n";
    assert_eq!(
        gemini_text(&aggregate_gemini_sse(stream.as_bytes()).unwrap()),
        "PONG"
    );
}

// go: internal/proxy/executor/zed_google_test.go::TestZedAggregateGeminiSSESkipsThoughtParts
#[test]
fn go_zed_aggregate_gemini_sse_skips_thought_parts() {
    let stream = "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"thinking...\",\"thought\":true},{\"text\":\"PONG\"}],\"role\":\"model\"}}]}\n\n";
    assert_eq!(
        gemini_text(&aggregate_gemini_sse(stream.as_bytes()).unwrap()),
        "PONG"
    );
}

// go: internal/proxy/executor/zed_google_test.go::TestZedAggregateGeminiSSENoEvents
#[test]
fn go_zed_aggregate_gemini_sse_no_events() {
    assert!(aggregate_gemini_sse(b"data: [DONE]\n\n").is_none());
}

// go: internal/proxy/executor/zed_tool_result_test.go::TestZedClaudeProviderRequest_AlwaysEmitsIsError
#[test]
fn go_zed_claude_provider_request_always_emits_is_error() {
    let cases = [
        (
            r#"{"messages":[
                {"role":"user","content":"run actions"},
                {"role":"assistant","content":"","tool_calls":[
                    {"id":"call_ok","type":"function","function":{"name":"read","arguments":"{}"}},
                    {"id":"call_err_status","type":"function","function":{"name":"exec","arguments":"{}"}},
                    {"id":"call_json_err","type":"function","function":{"name":"query","arguments":"{}"}}]},
                {"role":"tool","tool_call_id":"call_ok","content":"file contents"},
                {"role":"tool","tool_call_id":"call_err_status","status":"error","content":"command failed: exit status 1"},
                {"role":"tool","tool_call_id":"call_json_err","content":"{\"error\":\"not found\"}"}]}"#,
            vec![
                ("call_ok", false),
                ("call_err_status", true),
                ("call_json_err", true),
            ],
        ),
        (
            r#"{"anthropic_version":"2023-06-01","messages":[
                {"role":"user","content":"run action"},
                {"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"ls","input":{}}]},
                {"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"a.txt"}]}]}"#,
            vec![("t1", false)],
        ),
    ];
    for (input, expected) in cases {
        let request = claude_provider_request(
            input.as_bytes(),
            "claude-haiku-5-5",
            body_is_claude(input.as_bytes()),
        )
        .unwrap();
        let mut found = Vec::new();
        for message in request["messages"].as_array().unwrap() {
            for block in message["content"].as_array().into_iter().flatten() {
                if block["type"] == "tool_result" {
                    let flag = block["is_error"]
                        .as_bool()
                        .unwrap_or_else(|| panic!("no is_error: {block}"));
                    found.push((block["tool_use_id"].as_str().unwrap().to_owned(), flag));
                }
            }
        }
        let want: Vec<(String, bool)> = expected
            .iter()
            .map(|(id, flag)| ((*id).to_owned(), *flag))
            .collect();
        assert_eq!(found, want);
    }
}
