//! Batch of ported Go tests: the OpenCode Zen lanes, the OpenDesign chat lane, the free-model output
//! budget, the Responses passthrough, Perplexity Web and the Chat-to-Responses bridge.

use std::collections::{HashMap, HashSet};

use busbar_core::ClientFormat;
use busbar_providers::registry::ProviderFormat;
use serde_json::{Value, json};

use super::super::{
    exec::{drain, exec},
    support::{Recorded, Reply, install_web_search, mock},
};
use crate::{
    ExecRequest, Executor,
    providers::{opencode::identity, opencode_forward},
};

// ---- opencode_zen_test.go ----

fn sse(body: impl Into<Vec<u8>>) -> Reply {
    Reply::new(200, body).header("content-type", "text/event-stream")
}

const ZEN_CHAT_REPLY: &str = "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"zen-ok\"}}]}\n\ndata: [DONE]\n\n";
/// The Go stub sends only `response.completed`; the Rust stream gate treats an answer-less stream
/// as empty, so the stub carries one text delta first.
const ZEN_RESPONSES_REPLY: &str = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"zen-ok\"}\n\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\"}}\n\n";

fn claude_event(name: &str, payload: Value) -> String {
    format!("event: {name}\ndata: {payload}\n\n")
}

/// A complete one-text-block Messages stream (the Go stub sends the `message_start` alone, which
/// the Rust first-event gate rightly treats as an empty answer).
fn claude_text_stream(id: &str, text: &str) -> String {
    [
        claude_event(
            "message_start",
            json!({"type":"message_start","message":{"id":id,"type":"message","role":"assistant","model":"claude-sonnet-4-6-free","content":[],"stop_reason":null,"usage":{"input_tokens":10,"output_tokens":1}}}),
        ),
        claude_event(
            "content_block_start",
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        ),
        claude_event(
            "content_block_delta",
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":text}}),
        ),
        claude_event(
            "content_block_stop",
            json!({"type":"content_block_stop","index":0}),
        ),
        claude_event(
            "message_delta",
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":null},"usage":{"output_tokens":5}}),
        ),
        claude_event("message_stop", json!({"type":"message_stop"})),
    ]
    .concat()
}

fn claude_web_search_stream() -> String {
    [
        claude_event(
            "message_start",
            json!({"type":"message_start","message":{"id":"msg_1","type":"message","role":"assistant","model":"claude-sonnet-4-6-free","content":[],"stop_reason":null,"usage":{"input_tokens":10,"output_tokens":1}}}),
        ),
        claude_event(
            "content_block_start",
            json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_1","name":"websearch","input":{}}}),
        ),
        claude_event(
            "content_block_delta",
            json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"query\":\"koko seto jozjiz\"}"}}),
        ),
        claude_event(
            "content_block_stop",
            json!({"type":"content_block_stop","index":0}),
        ),
        claude_event(
            "message_delta",
            json!({"type":"message_delta","delta":{"stop_reason":"tool_use","stop_sequence":null},"usage":{"output_tokens":5}}),
        ),
        claude_event("message_stop", json!({"type":"message_stop"})),
    ]
    .concat()
}

fn chat_web_search_stream() -> String {
    format!(
        "data: {}\n\ndata: [DONE]\n\n",
        json!({"id":"c1","object":"chat.completion.chunk","created":1,"model":"m","choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[{"id":"call_web_1","type":"function","index":0,"function":{"name":"websearch","arguments":"{\"query\":\"koko seto jozjiz\"}"}}]},"finish_reason":"tool_calls"}]})
    )
}

fn chat_text_stream(text: &str) -> String {
    format!(
        "data: {}\n\ndata: [DONE]\n\n",
        json!({"id":"c2","object":"chat.completion.chunk","created":1,"model":"m","choices":[{"index":0,"delta":{"role":"assistant","content":text},"finish_reason":"stop"}]})
    )
}

fn responses_web_search_stream() -> String {
    let arguments = "{\"query\":\"koko seto jozjiz\"}";
    let call = json!({"id":"fc_1","type":"function_call","name":"websearch","call_id":"call_web_1","arguments":arguments});
    [
        claude_event(
            "response.output_item.added",
            json!({"type":"response.output_item.added","output_index":0,"item":{"id":"fc_1","type":"function_call","name":"websearch","call_id":"call_web_1","arguments":""}}),
        ),
        claude_event(
            "response.function_call_arguments.delta",
            json!({"type":"response.function_call_arguments.delta","output_index":0,"call_id":"call_web_1","delta":arguments}),
        ),
        claude_event(
            "response.function_call_arguments.done",
            json!({"type":"response.function_call_arguments.done","output_index":0,"call_id":"call_web_1","name":"websearch","arguments":arguments}),
        ),
        claude_event(
            "response.output_item.done",
            json!({"type":"response.output_item.done","output_index":0,"item":call.clone()}),
        ),
        claude_event(
            "response.completed",
            json!({"type":"response.completed","response":{"status":"completed","output":[call],"usage":{"input_tokens":10,"output_tokens":5}}}),
        ),
    ]
    .concat()
}

fn responses_event_stream(text: &str) -> String {
    [
        claude_event(
            "response.output_text.delta",
            json!({"type":"response.output_text.delta","delta":text}),
        ),
        claude_event(
            "response.completed",
            json!({"type":"response.completed"}),
        ),
    ]
    .concat()
}

/// Go `zenConfig`: the keyed zen lane with the connection's desktop identity.
fn zen_request(url: &str, model: &str, body: Value, client: ClientFormat, stream: bool) -> ExecRequest {
    let mut request = exec(
        "opencode-zen",
        model,
        &format!("{url}/zen/v1/chat/completions"),
        ProviderFormat::OpenAi,
        client,
        body,
        stream,
    );
    request.credential = "sk-zen".into();
    request.upstream.auth_header = Some("Authorization".into());
    request.upstream.headers = vec![
        ("x-opencode-client".into(), "desktop".into()),
        ("User-Agent".into(), "opencode/1.19.4".into()),
    ];
    request
}

fn hi_body(model: &str) -> Value {
    json!({"model":model,"messages":[{"role":"user","content":"hi"}],"stream":true})
}

/// Go `ForwardOpencodeZen` against a stub: the text the client is served.
async fn forward_zen(request: ExecRequest) -> String {
    let response = opencode_forward::execute(request)
        .await
        .unwrap_or_else(|error| panic!("ForwardOpencodeZen: {error:?}"));
    drain(response).await.0
}

/// Go `zenProbe.auth`: the credential header the upstream saw, the Claude key spelled out.
fn probe_auth(request: &Recorded) -> String {
    match request.header("x-api-key") {
        "" => request.header("authorization").to_owned(),
        key => format!("x-api-key:{key}"),
    }
}

// go: internal/proxy/executor/opencode_zen_test.go::TestForwardOpencodeZen_ChatLane
#[tokio::test]
async fn zen_chat_lane_reaches_chat_completions_with_the_bare_model() {
    let probe = mock(|_, _| sse(ZEN_CHAT_REPLY)).await;
    let served = forward_zen(zen_request(
        &probe.url,
        "deepseek-v4-pro",
        hi_body("deepseek-v4-pro"),
        ClientFormat::Chat,
        true,
    ))
    .await;
    let seen = &probe.requests()[0];
    assert_eq!(seen.path, "/zen/v1/chat/completions", "expected chat lane");
    let body = seen.json();
    assert_eq!(body["model"], "deepseek-v4-pro", "expected bare model id");
    assert_eq!(body["stream"], true, "expected stream:true forced");
    assert!(served.contains("zen-ok"), "served body must carry upstream text, got {served:?}");
}

// go: internal/proxy/executor/opencode_zen_test.go::TestForwardOpencodeZen_ResponsesLane
#[tokio::test]
async fn zen_responses_lane_translates_a_chat_client_in() {
    let probe = mock(|_, _| sse(ZEN_RESPONSES_REPLY)).await;
    forward_zen(zen_request(
        &probe.url,
        "muse-spark-1.3",
        hi_body("muse-spark-1.3"),
        ClientFormat::Chat,
        true,
    ))
    .await;
    let seen = &probe.requests()[0];
    assert_eq!(seen.path, "/zen/v1/responses", "expected responses lane");
    let body = seen.json();
    assert!(
        body.get("input").is_some(),
        "chat client body must be converted to Responses input[], got {body}"
    );
    assert_eq!(body["store"], false, "expected store:false, got {body}");
}

// go: internal/proxy/executor/opencode_zen_test.go::TestForwardOpencodeZen_MessagesLaneFromChatClient
#[tokio::test]
async fn zen_messages_lane_from_a_chat_client_uses_the_claude_key_header() {
    let stream = claude_text_stream("m1", "ok");
    let probe = mock(move |_, _| sse(stream.clone())).await;
    forward_zen(zen_request(
        &probe.url,
        "claude-sonnet-4-6",
        hi_body("claude-sonnet-4-6"),
        ClientFormat::Chat,
        true,
    ))
    .await;
    let seen = &probe.requests()[0];
    assert_eq!(seen.path, "/zen/v1/messages", "expected messages lane");
    assert_eq!(probe_auth(seen), "x-api-key:sk-zen", "expected raw x-api-key auth");
    let body = seen.json();
    assert!(
        !body["max_tokens"].is_null(),
        "OpenAI body must be given max_tokens, got {body}"
    );
}

// go: internal/proxy/executor/opencode_zen_test.go::TestForwardOpencodeZen_MessagesLaneFromClaudeClient
#[tokio::test]
async fn zen_messages_lane_keeps_a_claude_clients_own_format() {
    let stream = claude_text_stream("m1", "ok");
    let probe = mock(move |_, _| sse(stream.clone())).await;
    forward_zen(zen_request(
        &probe.url,
        "claude-sonnet-4-6",
        json!({"model":"claude-sonnet-4-6","max_tokens":256,"system":"be brief","messages":[{"role":"user","content":"hi"}],"stream":true}),
        ClientFormat::Claude,
        true,
    ))
    .await;
    let seen = &probe.requests()[0];
    assert_eq!(seen.path, "/zen/v1/messages", "expected messages lane");
    let body = seen.json();
    assert_eq!(body["system"], "be brief", "a Claude client body must not be rewritten, got {body}");
    assert!(
        body.get("max_tokens").is_some(),
        "max_tokens must survive on a native Claude body, got {body}"
    );
}

// go: internal/proxy/executor/opencode_zen_test.go::TestZenHeaders_AuthorizationPerLane
#[test]
fn zen_headers_authorization_per_lane() {
    for (name, free, want) in [
        ("paid lane carries the caller key", false, None),
        ("free lane carries the public credential", true, Some("Bearer public")),
    ] {
        let headers = opencode_forward::zen_headers(
            &HashMap::new(),
            "ses_000000000000ffffffffffffff",
            true,
            free,
        );
        assert_eq!(
            headers.get("Authorization").map(String::as_str),
            want,
            "{name}"
        );
    }
}

// go: internal/proxy/executor/opencode_zen_test.go::TestForwardOpencodeZen_PaidChatLaneSendsCallerKey
#[tokio::test]
async fn zen_paid_chat_lane_sends_the_callers_key() {
    let probe = mock(|_, _| sse(ZEN_CHAT_REPLY)).await;
    forward_zen(zen_request(
        &probe.url,
        "deepseek-v4-pro",
        hi_body("deepseek-v4-pro"),
        ClientFormat::Chat,
        true,
    ))
    .await;
    assert_eq!(
        probe_auth(&probe.requests()[0]),
        "Bearer sk-zen",
        "upstream Authorization must be the connection key"
    );
}

// go: internal/proxy/executor/opencode_zen_test.go::TestForwardOpencodeZen_ChatLaneFromResponsesClient
#[tokio::test]
async fn zen_chat_lane_from_a_responses_client_receives_messages() {
    let probe = mock(|_, _| sse(ZEN_CHAT_REPLY)).await;
    forward_zen(zen_request(
        &probe.url,
        "deepseek-v4-pro",
        json!({"model":"deepseek-v4-pro","input":[{"type":"message","role":"user","content":[{"type":"input_text","text":"hi"}]}],"stream":true}),
        ClientFormat::Responses,
        true,
    ))
    .await;
    let seen = &probe.requests()[0];
    assert_eq!(seen.path, "/zen/v1/chat/completions", "expected chat lane");
    let body = seen.json();
    assert!(
        body.get("input").is_none(),
        "chat lane must receive messages[], not Responses input[]: {body}"
    );
}

// go: internal/proxy/executor/opencode_zen_test.go::TestServesMessagesEndpoint_MultiLane
#[test]
fn serves_messages_endpoint_multi_lane() {
    assert!(
        opencode_forward::serves_messages_endpoint("commandcode-goat", "deepseek/deepseek-v4.1-flash"),
        "commandcode-goat deepseek/deepseek-v4.1-flash should serve /messages"
    );
    assert!(
        !opencode_forward::serves_messages_endpoint("commandcode-goat", "openai/gpt-6.2-sol"),
        "commandcode-goat openai/gpt-6.2-sol should not serve /messages"
    );
    assert!(
        !opencode_forward::serves_messages_endpoint("opencode-zen", "deepseek-v4-pro"),
        "curated opencode-zen deepseek-v4-pro should stay chat-only"
    );
    assert!(
        !opencode_forward::serves_messages_endpoint("opencode-go", "deepseek-v4.1-flash"),
        "opencode-go deepseek-v4.1-flash should not bypass OpenAI translation"
    );
}

fn normalized(input: &str) -> Value {
    let out = opencode_forward::normalize_zen_responses_body(input.as_bytes(), "muse-spark-1.3");
    serde_json::from_slice(&out).expect("normalized body is JSON")
}

// go: internal/proxy/executor/opencode_zen_test.go::TestNormalizeZenResponsesBody_StripsReasoningContinuity
#[test]
fn normalize_zen_responses_body_strips_reasoning_continuity() {
    let body = normalized(
        r#"{"model":"muse-spark-1.3","input":[
        {"type":"reasoning","id":"rs_1","encrypted_content":"blob"},
        {"type":"message","role":"user","content":[{"type":"input_text","text":"hi"}],"encrypted_content":"blob"}],
        "reasoning_effort":"max","max_tokens":100,"store":true,"tool_choice":{"type":"function","name":"bash"}}"#,
    );
    let list = body["input"].as_array().expect("input list");
    assert_eq!(list.len(), 1, "reasoning item must be dropped, got {body}");
    assert!(
        list[0].get("encrypted_content").is_none(),
        "encrypted_content must be stripped: {body}"
    );
    assert!(
        !body["max_output_tokens"].is_null() && body["max_tokens"].is_null(),
        "output cap must move to max_output_tokens: {body}"
    );
    assert_eq!(body["store"], false, "store must be forced false: {body}");
    assert!(
        body["reasoning"]["effort"] == "max" && body["reasoning"]["summary"] == "auto",
        "reasoning_effort must fold into a reasoning object: {body}"
    );
    assert_eq!(
        body["tool_choice"], "auto",
        "muse-spark-1.3 must send an explicit auto tool_choice: {body}"
    );
}

// go: internal/proxy/executor/opencode_zen_test.go::TestNormalizeZenResponsesBody_ReasoningShapes
#[test]
fn normalize_zen_responses_body_reasoning_shapes() {
    struct Case {
        name: &'static str,
        input: &'static str,
        want_effort: &'static str,
        want_summary: Value,
        want_absent: bool,
    }
    let cases = [
        Case {
            name: "chat effort nests with an auto summary",
            input: r#"{"model":"muse-spark-1.3","reasoning_effort":"high"}"#,
            want_effort: "high",
            want_summary: json!("auto"),
            want_absent: false,
        },
        Case {
            name: "none removes the reasoning field entirely",
            input: r#"{"model":"muse-spark-1.3","reasoning_effort":"none"}"#,
            want_effort: "",
            want_summary: Value::Null,
            want_absent: true,
        },
        Case {
            name: "none is case and space insensitive",
            input: r#"{"model":"muse-spark-1.3","reasoning_effort":" None "}"#,
            want_effort: "",
            want_summary: Value::Null,
            want_absent: true,
        },
        Case {
            name: "an existing summary is preserved",
            input: r#"{"model":"muse-spark-1.3","reasoning_effort":"low","reasoning":{"summary":"detailed"}}"#,
            want_effort: "low",
            want_summary: json!("detailed"),
            want_absent: false,
        },
        Case {
            name: "none drops a reasoning object the client had set too",
            input: r#"{"model":"muse-spark-1.3","reasoning_effort":"none","reasoning":{"effort":"max","summary":"auto"}}"#,
            want_effort: "",
            want_summary: Value::Null,
            want_absent: true,
        },
        Case {
            name: "a request with no effort is left alone",
            input: r#"{"model":"muse-spark-1.3"}"#,
            want_effort: "",
            want_summary: Value::Null,
            want_absent: false,
        },
    ];
    for case in cases {
        let body = normalized(case.input);
        assert!(
            body.get("reasoning_effort").is_none(),
            "{}: a top-level reasoning_effort must never reach a strict Responses lane: {body}",
            case.name
        );
        if case.want_absent {
            assert!(
                body.get("reasoning").is_none(),
                "{}: reasoning must be removed for effort none: {body}",
                case.name
            );
            continue;
        }
        if case.want_effort.is_empty() {
            continue;
        }
        let reasoning = body["reasoning"]
            .as_object()
            .unwrap_or_else(|| panic!("{}: reasoning must be a nested object: {body}", case.name));
        assert_eq!(reasoning["effort"], case.want_effort, "{}", case.name);
        assert_eq!(reasoning["summary"], case.want_summary, "{}", case.name);
    }
}

// go: internal/proxy/executor/opencode_zen_test.go::TestForwardOpencodeZen_KeyedLaneStaysOnZenV1
#[tokio::test]
async fn zen_keyed_lane_stays_on_zen_v1() {
    for (model, want, reply) in [
        ("big-pickle", "/zen/v1/chat/completions", ZEN_CHAT_REPLY),
        ("deepseek-v4-pro", "/zen/v1/chat/completions", ZEN_CHAT_REPLY),
        ("grok-4.6", "/zen/v1/responses", ZEN_RESPONSES_REPLY),
    ] {
        let probe = mock(move |_, _| sse(reply)).await;
        forward_zen(zen_request(&probe.url, model, hi_body(model), ClientFormat::Chat, true)).await;
        let seen = &probe.requests()[0];
        assert_eq!(seen.path, want, "model {model:?} must reach the keyed lane");
        assert_eq!(
            seen.header("user-agent"),
            identity::DEFAULT_V1_UA,
            "model {model:?} must send the v1 identity"
        );
        assert_eq!(seen.header("x-opencode-client"), "desktop", "model {model:?}");
    }
}

// go: internal/proxy/executor/opencode_zen_test.go::TestZenShapedBodyFollowsTheDestinationGate
#[test]
fn zen_shaped_body_follows_the_destination_gate() {
    let client = br#"{"model":"x","messages":[{"role":"user","content":"hi"}],"tools":[{"type":"function","function":{"name":"Bash","parameters":{"type":"object"}}}]}"#;

    // free id gets the CLI 2.x fingerprint
    let (out, _) = opencode_forward::zen_shaped_body(client, "deepseek-v4-flash-free", true);
    let payload: Value = serde_json::from_slice(&out).expect("shaped body is JSON");
    let tools = payload["tools"].as_array().expect("tools");
    let names: HashSet<&str> = tools
        .iter()
        .filter_map(|tool| tool.pointer("/function/name").and_then(Value::as_str))
        .collect();
    assert!(
        names.contains("read") && names.contains("shell"),
        "a free request must carry the genuine \"read\" and \"shell\" fingerprint, got {names:?}"
    );
    assert!(
        names.contains("f1") && !names.contains("Bash"),
        "a caller tool must stay declared, under an alias, got {names:?}"
    );
    assert_eq!(
        tools.len(),
        13,
        "a free request must declare the caller tool plus the 12 built-in placeholders"
    );
    let system = payload["messages"][0]["content"].as_str().unwrap_or_default();
    assert!(
        system.contains("inert placeholders"),
        "the direct-call note must be in the system text: {payload}"
    );
    assert!(
        !system.contains("# Code Mode"),
        "Code Mode section must be stripped: {payload}"
    );

    // paid id keeps the legacy quartet collapse
    let (out, names) = opencode_forward::zen_shaped_body(client, "deepseek-v4-pro", false);
    assert_eq!(
        names.get("bash").map(String::as_str),
        Some("Bash"),
        "paid request must collapse Bash -> bash, got map {names:?}"
    );
    assert!(
        String::from_utf8_lossy(&out).contains(r#""name":"bash""#),
        "paid request must declare bash, got {}",
        String::from_utf8_lossy(&out)
    );
}

// go: internal/proxy/executor/opencode_zen_test.go::TestForwardOpencodeZen_FreeModelTakesInferenceGate
#[tokio::test]
async fn zen_free_models_take_the_inference_gate() {
    for (model, want, reply) in [
        ("deepseek-v4-flash-free", "/inference/openai/v1/chat/completions", ZEN_CHAT_REPLY),
        ("muse-spark-1.3-contributor-free", "/inference/openai/v1/responses", ZEN_RESPONSES_REPLY),
        ("subq-savant-1.4-free", "/inference/openai/v1/responses", ZEN_RESPONSES_REPLY),
    ] {
        let probe = mock(move |_, _| sse(reply)).await;
        forward_zen(zen_request(&probe.url, model, hi_body(model), ClientFormat::Chat, true)).await;
        let seen = &probe.requests()[0];
        assert_eq!(seen.path, want, "model {model:?} must reach the inference gate");
        assert_eq!(
            seen.header("authorization"),
            "Bearer public",
            "model {model:?} must send the public credential the gate expects"
        );
        assert_eq!(
            seen.header("user-agent"),
            identity::DEFAULT_UA,
            "model {model:?} must send the v2 identity"
        );
        assert_eq!(seen.header("x-opencode-client"), "cli", "model {model:?}");
    }
}

// go: internal/proxy/executor/opencode_zen_test.go::TestForwardZenMessages_FreeLaneTakesTheStealthForwarder
#[tokio::test]
async fn zen_free_messages_lane_takes_the_stealth_forwarder() {
    let stream = claude_text_stream("m1", "ok");
    let probe = mock(move |_, _| sse(stream.clone())).await;
    forward_zen(zen_request(
        &probe.url,
        "claude-sonnet-4-6-free",
        json!({"model":"claude-sonnet-4-6-free","max_tokens":256,"system":"be brief","messages":[{"role":"user","content":"hi"}],"stream":true}),
        ClientFormat::Claude,
        true,
    ))
    .await;
    let seen = &probe.requests()[0];
    assert_eq!(
        seen.path, "/inference/v1/messages",
        "expected the legacy inference messages lane"
    );
    assert_eq!(probe_auth(seen), "Bearer public", "expected the public credential");
    let body = seen.json();
    let system = body["system"].as_str().unwrap_or_default();
    assert!(
        system.starts_with("You are an AI agent running in OpenCode, a coding agent harness."),
        "a native Claude system must gain the harness preamble, got {:.80}",
        system
    );
    assert!(
        system.contains("be brief") && system.contains("inert placeholders"),
        "the caller system text and the direct-call note must both survive"
    );
    assert!(
        !system.contains("# Code Mode"),
        "Code Mode section must be stripped, got {:.80}",
        system
    );
    let tools = body["tools"].as_array().expect("tools");
    assert_eq!(
        tools.len(),
        12,
        "the messages lane must declare exactly the 12 built-in placeholders"
    );
    for tool in tools {
        assert!(
            tool.get("input_schema").is_some(),
            "claude-shaped tool lost input_schema: {tool}"
        );
    }
}

/// The text of the first request body the stub saw in round `n`.
fn round_body(requests: &[Recorded], n: usize) -> String {
    String::from_utf8_lossy(&requests[n].body).into_owned()
}

/// Shared checks of the three free web loops: one search ran, a second round carried its
/// results, the final answer came back and the builtin call never reached the client.
fn assert_web_loop(searches: &[String], requests: &[Recorded], served: &str) {
    assert_eq!(searches.last().map(String::as_str), Some("koko seto jozjiz"), "executed queries = {searches:?}");
    assert_eq!(requests.len(), 2, "upstream rounds = {}, want 2", requests.len());
    assert!(
        round_body(requests, 1).contains("Koko Seto hasil pencarian"),
        "round-2 body lacks executed results: {}",
        round_body(requests, 1)
    );
    assert!(served.contains("Koko Seto adalah penari"), "final answer missing: {served}");
    assert!(
        !served.contains(r#""name":"websearch""#),
        "builtin web call leaked to client: {served}"
    );
}

// go: internal/proxy/executor/opencode_zen_test.go::TestForwardOpencodeZen_FreeChatBuiltinWebSearchIsExecuted
#[tokio::test]
async fn zen_free_chat_builtin_web_search_is_executed() {
    let web = install_web_search("Koko Seto hasil pencarian").await;
    let probe = mock(|n, _| {
        if n == 1 {
            sse(chat_web_search_stream())
        } else {
            sse(chat_text_stream("Koko Seto adalah penari"))
        }
    })
    .await;
    let served = forward_zen(zen_request(
        &probe.url,
        "deepseek-v4-flash-free",
        json!({"model":"deepseek-v4-flash-free","messages":[{"role":"user","content":"cari di internet siapa koko seto jozjiz"}],"stream":false}),
        ClientFormat::Chat,
        false,
    ))
    .await;
    let searches = web.searches.lock().unwrap().clone();
    assert_web_loop(&searches, &probe.requests(), &served);
}

// go: internal/proxy/executor/opencode_zen_test.go::TestForwardOpencodeZen_FreeResponsesBuiltinWebSearchIsExecuted
#[tokio::test]
async fn zen_free_responses_builtin_web_search_is_executed() {
    let web = install_web_search("Koko Seto hasil pencarian").await;
    let probe = mock(|n, _| {
        if n == 1 {
            sse(responses_web_search_stream())
        } else {
            sse(responses_event_stream("Koko Seto adalah penari"))
        }
    })
    .await;
    let served = forward_zen(zen_request(
        &probe.url,
        "muse-spark-1.3-contributor-free",
        json!({"model":"muse-spark-1.3-contributor-free","messages":[{"role":"user","content":"cari di internet siapa koko seto jozjiz"}],"stream":false}),
        ClientFormat::Chat,
        false,
    ))
    .await;
    let searches = web.searches.lock().unwrap().clone();
    assert_web_loop(&searches, &probe.requests(), &served);
}

// go: internal/proxy/executor/opencode_zen_test.go::TestForwardOpencodeZen_FreeMessagesBuiltinWebSearchIsExecuted
#[tokio::test]
async fn zen_free_messages_builtin_web_search_is_executed() {
    let web = install_web_search("Koko Seto hasil pencarian").await;
    let probe = mock(|n, _| {
        if n == 1 {
            sse(claude_web_search_stream())
        } else {
            sse(claude_text_stream("msg_2", "Koko Seto adalah penari"))
        }
    })
    .await;
    let served = forward_zen(zen_request(
        &probe.url,
        "claude-sonnet-4-6-free",
        json!({"model":"claude-sonnet-4-6-free","max_tokens":256,"system":"be brief","messages":[{"role":"user","content":"cari di internet siapa koko seto jozjiz"}],"stream":true}),
        ClientFormat::Claude,
        true,
    ))
    .await;
    let searches = web.searches.lock().unwrap().clone();
    assert_web_loop(&searches, &probe.requests(), &served);
}

// ---- opendesign_lift_reasoning_test.go ----

/// An OpenDesign request on `model` against a loopback stub, streamed like every Rust client.
fn open_design_request(url: &str, model: &str, body: Value, client: ClientFormat) -> ExecRequest {
    let mut request = exec("opendesign", model, url, ProviderFormat::OpenAi, client, body, true);
    request.credential = "sk-amr-test".into();
    request
}

async fn forward_open_design(request: ExecRequest) -> String {
    let response = crate::providers::opendesign::OpenDesignExecutor
        .execute(request)
        .await
        .unwrap_or_else(|error| panic!("ForwardOpenDesign: {error:?}"));
    drain(response).await.0
}

// go: internal/proxy/executor/opendesign_lift_reasoning_test.go::TestForwardOpenDesign_LiftsReasoningAliasesOnChatLane
#[tokio::test]
async fn open_design_lifts_reasoning_aliases_on_the_chat_lane() {
    let upstream = mock(|_, _| {
        sse("data: {\"choices\":[{\"index\":0,\"delta\":{\"reasoning\":\"hmm\"}}]}\n\ndata: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"}}]}\n\ndata: [DONE]\n\n")
    })
    .await;
    let out = forward_open_design(open_design_request(
        &upstream.url,
        "deepseek-v3",
        json!({"model":"deepseek-v3","messages":[{"role":"user","content":"hi"}],"stream":true}),
        ClientFormat::Chat,
    ))
    .await;
    assert!(
        out.contains(r#""reasoning_content":"hmm""#),
        "reasoning_content not lifted on the chat lane:\n{out}"
    );
    assert!(
        out.contains(r#""reasoning":"hmm""#),
        "the alias must stay intact for clients that read it:\n{out}"
    );
    assert!(
        out.contains(r#""content":"hi""#) && out.contains("[DONE]"),
        "payload framing damaged:\n{out}"
    );
}

// go: internal/proxy/executor/opendesign_lift_reasoning_test.go::TestForwardOpenDesign_LeavesAliasFreeStreamsAlone
#[tokio::test]
async fn open_design_leaves_alias_free_streams_alone() {
    // The Rust chat relay closes a stream that lacks a terminal frame (Go relays the bytes as
    // sent), so the frame under test is checked verbatim inside a stream that carries its own.
    let frame = "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"}}]}\n\n";
    let upstream = mock(move |_, _| {
        sse(format!(
            "{frame}data: {{\"choices\":[{{\"index\":0,\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\ndata: [DONE]\n\n"
        ))
    })
    .await;
    let out = forward_open_design(open_design_request(
        &upstream.url,
        "deepseek-v3",
        json!({"model":"deepseek-v3","messages":[{"role":"user","content":"hi"}],"stream":true}),
        ClientFormat::Chat,
    ))
    .await;
    assert!(out.contains(frame), "alias-free frame rewritten:\n{out}");
    assert!(!out.contains("reasoning_content"), "an alias-free stream gained reasoning:\n{out}");
    // The lift itself parses nothing it does not have to touch.
    let bytes = crate::providers::opencode_bridge::lift_reasoning_aliases_sse(frame.as_bytes());
    assert_eq!(bytes, frame.as_bytes(), "alias-free stream rewritten");
}

// go: internal/proxy/executor/opendesign_lift_reasoning_test.go::TestForwardOpenDesign_ResponsesLaneIsNotLifted
#[tokio::test]
async fn open_design_responses_lane_is_not_lifted() {
    let upstream = mock(|_, _| {
        sse("data: {\"choices\":[{\"index\":0,\"delta\":{\"reasoning\":\"hmm\"}}]}\n\n")
    })
    .await;
    let out = forward_open_design(open_design_request(
        &upstream.url,
        "deepseek-v4-pro",
        json!({"model":"deepseek-v4-pro","input":[{"role":"user","content":"hi"}]}),
        ClientFormat::Responses,
    ))
    .await;
    assert!(
        !out.contains("reasoning_content"),
        "Responses lane must not be lifted:\n{out}"
    );
    // The Rust relay closes a Responses stream that lacks its terminal event, so the relayed
    // frame is the first one.
    let first = out.trim().split("\n\n").next().unwrap_or_default();
    let payload = first.strip_prefix("data: ").unwrap_or(first);
    serde_json::from_str::<Value>(payload)
        .unwrap_or_else(|error| panic!("Responses payload no longer parses: {error}: {out}"));
}

// go: internal/proxy/executor/opendesign_lift_reasoning_test.go::TestSSEPayloadPatchReader_PatchesTheTailRead
#[tokio::test]
async fn sse_payload_patch_patches_every_line_of_a_tail_read() {
    use futures::StreamExt;
    let tail = "data: {\"choices\":[{\"index\":0,\"delta\":{\"reasoning\":\"hmm\"}}]}\n\ndata: [DONE]\n\n";
    let out = crate::providers::opencode_bridge::lift_reasoning_aliases_sse(tail.as_bytes());
    let out = String::from_utf8(out).expect("utf-8");
    assert!(
        out.contains(r#""reasoning_content":"hmm""#),
        "tail read left the payload unpatched:\n{out}"
    );
    assert!(out.ends_with("data: [DONE]\n\n"), "framing damaged:\n{out}");

    // The readers patch whole lines: a payload split across reads, and an unterminated payload
    // delivered by the last read, are both lifted.
    for split in [
        vec!["data: {\"choices\":[{\"index\":0,\"delta\":{\"reaso", "ning\":\"hmm\"}}]}\n\ndata: [DONE]\n\n"],
        vec!["data: {\"choices\":[{\"index\":0,\"delta\":{\"reasoning\":\"hmm\"}}]}"],
    ] {
        let chunks = split.clone();
        let stream: crate::ByteStream = Box::pin(futures::stream::iter(
            chunks.into_iter().map(|chunk| Ok(bytes::Bytes::from(chunk))),
        ));
        let lifted: Vec<u8> = crate::providers::opencode_forward::lift_aligned(stream)
            .map(|chunk| chunk.expect("chunk").to_vec())
            .concat()
            .await;
        let lifted = String::from_utf8(lifted).expect("utf-8");
        assert!(lifted.contains(r#""reasoning_content":"hmm""#), "{split:?} -> {lifted}");
        let raw: crate::providers::opencode_lane::RawStream = Box::pin(futures::stream::iter(
            split.into_iter().map(|chunk| Ok(bytes::Bytes::from(chunk))),
        ));
        let lifted: Vec<u8> = crate::providers::opencode_forward::lift_stream(raw)
            .map(|chunk| chunk.expect("chunk").to_vec())
            .concat()
            .await;
        let lifted = String::from_utf8(lifted).expect("utf-8");
        assert!(lifted.contains(r#""reasoning_content":"hmm""#), "lane stream: {lifted}");
    }
}

// ---- output_budget_test.go ----

// go: internal/proxy/executor/output_budget_test.go::TestClampOpenCodeOutputBudgetResolvesFreeModels
#[test]
fn clamp_open_code_output_budget_resolves_free_models() {
    for model in [
        "mimo-v2.6-flash-free",
        "glm-5.3-flash-free",
        "space-bunny-free",
        "big-pickle",
        "longcat-2.5-preview-free",
        "nemotron-3-ultra-free",
        "deepseek-v4.1-flash-free",
    ] {
        let mut body = json!({"max_tokens": 50});
        crate::output_budget::clamp_open_code_output_budget(&mut body, "opencode", model);
        assert_eq!(
            body["max_tokens"], 5120,
            "{model}: budget must reach the reasoning floor"
        );
        assert_eq!(body.as_object().map(|object| object.len()), Some(1), "{model}");
    }
}

// go: internal/proxy/executor/output_budget_test.go::TestSSEToOpenAIJSONKeepsUsageFromAnEmptyChoicesChunk
#[test]
fn sse_to_openai_json_keeps_usage_from_an_empty_choices_chunk() {
    let raw = concat!(
        r#"data: {"id":"c1","object":"chat.completion.chunk","created":1,"model":"m","choices":[{"index":0,"delta":{"content":"hi"},"finish_reason":null}]}"#,
        "\n\n",
        r#"data: {"id":"c1","object":"chat.completion.chunk","created":1,"model":"m","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}"#,
        "\n\n",
        r#"data: {"id":"c1","object":"chat.completion.chunk","created":1,"model":"m","choices":[],"usage":{"prompt_tokens":11,"completion_tokens":7,"total_tokens":18}}"#,
        "\n\n",
        "data: [DONE]\n\n",
    );
    let out = crate::providers::codebuddy::sse_to_openai_json(raw.as_bytes())
        .expect("expected an aggregated chat completion");
    let choices = out["choices"].as_array().expect("choices");
    assert!(
        choices.len() == 1 && choices[0]["message"]["content"] == "hi",
        "choices = {choices:?}, want the content preserved"
    );
    assert!(
        !out["usage"].is_null(),
        "usage missing: the trailing empty-choices chunk must be read"
    );
    assert_eq!(
        (
            out["usage"]["prompt_tokens"].as_u64(),
            out["usage"]["completion_tokens"].as_u64(),
            out["usage"]["total_tokens"].as_u64()
        ),
        (Some(11), Some(7), Some(18)),
        "usage = {}, want 11/7/18",
        out["usage"]
    );
}

// ---- passthrough_responses_test.go ----

fn responses_with_metadata() -> &'static str {
    r#"{"id":"resp_1","object":"response","status":"completed","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"hi"}]}],"client_metadata":{"foo":"bar"}}"#
}

fn responses_without_metadata() -> &'static str {
    r#"{"id":"resp_1","object":"response","status":"completed","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"hi"}]}]}"#
}

// go: internal/proxy/executor/passthrough_responses_test.go::TestStripClientMetadata_RemovesFromResponseBody
#[test]
fn strip_client_metadata_removes_it_from_a_response_body() {
    let mut stripped: Value = serde_json::from_str(responses_with_metadata()).unwrap();
    crate::responses_bridge::strip_client_metadata(&mut stripped);
    for key in ["id", "object", "status", "output"] {
        assert!(stripped.get(key).is_some(), "result missing key {key:?}; got {stripped}");
    }
    assert!(
        stripped.get("client_metadata").is_none(),
        "result still has client_metadata; got {stripped}"
    );

    let mut clean: Value = serde_json::from_str(responses_without_metadata()).unwrap();
    let before = clean.clone();
    crate::responses_bridge::strip_client_metadata(&mut clean);
    assert_eq!(clean, before, "a body without client_metadata must stay untouched");

    // Go also returns bytes that are no JSON unchanged; the Rust relay parses first, so the
    // equivalent is a document that is not an object.
    let mut text = json!("not-json");
    crate::responses_bridge::strip_client_metadata(&mut text);
    assert_eq!(text, json!("not-json"));
}

/// A Responses client served by a Responses upstream: the non-stream passthrough lane.
async fn passthrough_responses(body: &'static str) -> String {
    let upstream = mock(move |_, _| Reply::new(200, body).header("content-type", "application/json")).await;
    let request = exec(
        "openai",
        "gpt-x",
        &upstream.url,
        ProviderFormat::OpenAiResponses,
        ClientFormat::Responses,
        json!({"model":"gpt-x","input":"hi"}),
        false,
    );
    let response = crate::OpenAiExecutor
        .execute(request)
        .await
        .unwrap_or_else(|error| panic!("passthroughResponses: {error:?}"));
    assert_eq!(response.status, 200);
    drain(response).await.0
}

// go: internal/proxy/executor/passthrough_responses_test.go::TestPassthroughResponses_StripsClientMetadata
#[tokio::test]
async fn passthrough_responses_strips_client_metadata() {
    let out = passthrough_responses(responses_with_metadata()).await;
    assert!(
        !out.contains("client_metadata"),
        "client_metadata leaked into the response:\n{out}"
    );
    assert!(
        out.contains(r#""status":"completed""#),
        "response body was altered beyond stripping client_metadata:\n{out}"
    );
}

// go: internal/proxy/executor/passthrough_responses_test.go::TestPassthroughResponses_LeavesMetadataFreeBodyUntouched
#[tokio::test]
async fn passthrough_responses_leaves_a_metadata_free_body_untouched() {
    let out = passthrough_responses(responses_without_metadata()).await;
    assert!(
        !out.contains("client_metadata"),
        "client_metadata appeared in a clean response:\n{out}"
    );
    let parsed: Value = serde_json::from_str(&out)
        .unwrap_or_else(|error| panic!("passthroughResponses produced unparseable JSON {out:?}: {error}"));
    for key in ["id", "object", "status", "output"] {
        assert!(parsed.get(key).is_some(), "result missing key {key:?}; got {parsed}");
    }
}

// ---- perplexity_web_test.go ----

fn perplexity_request(url: &str, body: Value, stream: bool) -> ExecRequest {
    let mut request = exec(
        "perplexity-web",
        "pplx-auto",
        url,
        ProviderFormat::OpenAi,
        ClientFormat::Chat,
        body,
        stream,
    );
    request.credential = "cookie-value".into();
    request
}

// go: internal/proxy/executor/perplexity_web_test.go::TestForwardPerplexityWebNonStream
#[tokio::test]
async fn perplexity_web_non_stream_serves_an_openai_answer() {
    let upstream = mock(|_, _| {
        Reply::new(
            200,
            "data: {\"backend_uuid\":\"b1\",\"blocks\":[{\"intended_usage\":\"markdown_block\",\"markdown_block\":{\"progress\":\"DONE\",\"chunks\":[\"Answer [1] here.\"]}}]}\n\nevent: end_of_stream\n\n",
        )
        .header("content-type", "text/event-stream")
    })
    .await;
    let request = perplexity_request(
        &upstream.url,
        json!({"model":"pplx-auto","messages":[{"role":"user","content":"hi"}]}),
        false,
    );
    let response = crate::providers::perplexity_web::PerplexityWebExecutor
        .execute(request)
        .await
        .expect("forward");
    assert_eq!(response.status, 200);
    let (body, _) = drain(response).await;

    let seen = &upstream.requests()[0];
    assert!(
        seen.header("cookie").contains("__Secure-next-auth.session-token"),
        "no session cookie sent: {:?}",
        seen.header("cookie")
    );
    assert_eq!(seen.header("x-app-apiclient"), "default");
    assert!(seen.json().get("params").is_some(), "request is not the Perplexity envelope");

    let out: Value = serde_json::from_str(&body).unwrap_or_else(|error| panic!("parse: {error}: {body}"));
    let choices = out["choices"].as_array().expect("choices");
    assert_eq!(choices.len(), 1, "choices = {}", choices.len());
    let content = choices[0]["message"]["content"].as_str().unwrap_or_default();
    assert!(content.contains("Answer"), "content = {content:?}");
    // Citations are stripped on the way out.
    assert!(!content.contains("[1]"), "citation marker survived: {content:?}");
}

// go: internal/proxy/executor/perplexity_web_test.go::TestForwardPerplexityWebStream
#[tokio::test]
async fn perplexity_web_stream_emits_chunks_that_concatenate_to_the_answer() {
    let upstream = mock(|_, _| {
        Reply::new(
            200,
            "data: {\"blocks\":[{\"intended_usage\":\"markdown_block\",\"markdown_block\":{\"progress\":\"PENDING\",\"chunks\":[\"Hel\"]}}]}\n\ndata: {\"blocks\":[{\"intended_usage\":\"markdown_block\",\"markdown_block\":{\"progress\":\"PENDING\",\"chunks\":[\"lo\"]}}]}\n\nevent: end_of_stream\n\n",
        )
        .header("content-type", "text/event-stream")
    })
    .await;
    let request = perplexity_request(
        &upstream.url,
        json!({"model":"pplx-auto","messages":[{"role":"user","content":"hi"}],"stream":true}),
        true,
    );
    let response = crate::providers::perplexity_web::PerplexityWebExecutor
        .execute(request)
        .await
        .expect("forward");
    let (body, _) = drain(response).await;
    assert!(body.contains("data: [DONE]"), "stream did not terminate with [DONE]");
    let mut content = String::new();
    for line in body.split('\n') {
        let Some(payload) = line.strip_prefix("data: ") else {
            continue;
        };
        if payload.contains("[DONE]") {
            continue;
        }
        let Ok(chunk) = serde_json::from_str::<Value>(payload) else {
            continue;
        };
        if let Some(text) = chunk
            .pointer("/choices/0/delta/content")
            .and_then(Value::as_str)
        {
            content.push_str(text);
        }
    }
    assert_eq!(content, "Hello", "streamed content");
}

// ---- responses_bridge_incomplete_test.go and responses_bridge_test.go ----

/// Go `toolArgsStream`: a Chat Completions stream carrying one tool call whose argument text is
/// split across at most `n` fragments. An empty `finish` is a stream that died; the second value
/// is the number of argument fragments emitted.
fn tool_args_stream(args: &str, n: usize, finish: &str) -> (String, usize) {
    let mut out = String::from(
        "data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"exec_command\",\"arguments\":\"\"}}]}}]}\n\n",
    );
    let mut sent = 0;
    if n > 0 && !args.is_empty() {
        let size = args.len().div_ceil(n);
        let mut start = 0;
        while start < args.len() {
            let end = (start + size).min(args.len());
            let fragment = serde_json::to_string(&args[start..end]).unwrap();
            out.push_str(&format!(
                "data: {{\"id\":\"c1\",\"choices\":[{{\"index\":0,\"delta\":{{\"tool_calls\":[{{\"index\":0,\"function\":{{\"arguments\":{fragment}}}}}]}}}}]}}\n\n"
            ));
            sent += 1;
            start = end;
        }
    }
    out.push_str(finish);
    (out, sent)
}

const TOOL_FINISH_FRAME: &str = "data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5}}\n\n";

/// Go `StreamChatToResponses`: a Chat upstream stream replayed for a `/v1/responses` client.
async fn chat_stream_to_responses(upstream_stream: String) -> String {
    let upstream = mock(move |_, _| sse(upstream_stream.clone())).await;
    let request = exec(
        "openai",
        "gpt-x",
        &upstream.url,
        ProviderFormat::OpenAi,
        ClientFormat::Responses,
        json!({"model":"gpt-x","input":"hi","stream":true}),
        true,
    );
    let response = crate::OpenAiExecutor
        .execute(request)
        .await
        .unwrap_or_else(|error| panic!("StreamChatToResponses: {error:?}"));
    drain(response).await.0
}

// go: internal/proxy/executor/responses_bridge_incomplete_test.go::TestStreamChatToResponses_TruncatedToolArgumentsReportIncomplete
#[tokio::test]
async fn truncated_tool_arguments_report_incomplete() {
    // A ~1000-byte argument payload the upstream cut mid-token: the closing quote and brace
    // never arrive, so the buffer cannot parse.
    let full = format!(
        "{}{}{}",
        r#"{"cmd":"python3 - <<'PY'\n"#,
        r"# line: some varied sentence about robots\n".repeat(20),
        r#"PY"}"#
    );
    let truncated = &full[..full.len() - 8];
    let (upstream_stream, fragments) = tool_args_stream(truncated, 130, "");
    let body = chat_stream_to_responses(upstream_stream).await;

    assert!(
        body.contains("event: response.incomplete"),
        "truncated stream was not closed with response.incomplete:\n{body}"
    );
    assert!(
        !body.contains(r#""type":"response.completed""#),
        "truncated stream was reported as a completed turn"
    );
    assert!(
        body.contains(r#""status":"incomplete""#),
        "terminal response has no incomplete status"
    );
    assert!(
        body.contains(r#""reason":"tool_call_arguments_incomplete""#),
        "terminal response does not name the reason"
    );
    // The fragments that did arrive must still reach the client: it is the only party that can
    // decide what to do with a partial argument.
    assert_eq!(
        body.matches("event: response.function_call_arguments.delta").count(),
        fragments,
        "argument delta events"
    );
}

// go: internal/proxy/executor/responses_bridge_incomplete_test.go::TestStreamChatToResponses_CompleteToolArgumentsStayCompleted
#[tokio::test]
async fn complete_tool_arguments_stay_completed() {
    let (upstream_stream, _) = tool_args_stream(r#"{"cmd":"ls -la /tmp"}"#, 3, TOOL_FINISH_FRAME);
    let body = chat_stream_to_responses(upstream_stream).await;

    assert!(
        body.contains("event: response.completed"),
        "a complete turn was not closed with response.completed:\n{body}"
    );
    assert!(
        !body.contains("response.incomplete"),
        "a complete turn was reported as incomplete:\n{body}"
    );
    assert!(
        body.contains(r#""arguments":"{\"cmd\":\"ls -la /tmp\"}""#),
        "the arguments did not survive the bridge:\n{body}"
    );
}

const CHAT_STREAM_WITH_ANSWER: &str = concat!(
    "data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Hel\"}}]}\n\n",
    "data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"lo\"}}]}\n\n",
    "data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":7,\"completion_tokens\":3}}\n\n",
    "data: [DONE]\n\n",
);

// go: internal/proxy/executor/responses_bridge_test.go::TestStreamChatToResponses_ReplaysChatStream
#[tokio::test]
async fn chat_stream_replays_as_responses_events() {
    let body = chat_stream_to_responses(CHAT_STREAM_WITH_ANSWER.to_owned()).await;
    for want in [
        "event: response.created",
        "event: response.output_text.delta",
        "event: response.completed",
    ] {
        assert!(body.contains(want), "missing {want:?} in bridge output:\n{body}");
    }
    assert!(
        !body.contains("chat.completion.chunk"),
        "Chat Completions frames leaked to a Responses client:\n{body}"
    );
    assert!(
        body.contains(r#""text":"Hello""#),
        "expected the completed item to carry the joined answer, got:\n{body}"
    );
}

// go: internal/proxy/executor/responses_bridge_test.go::TestStreamChatToResponses_TruncatedStreamStillCompletes
#[tokio::test]
async fn truncated_chat_stream_still_completes() {
    let truncated =
        "data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"partial\"}}]}\n\n";
    let body = chat_stream_to_responses(truncated.to_owned()).await;
    assert!(
        body.contains("event: response.completed"),
        "truncated stream produced no terminal event:\n{body}"
    );
}

// go: internal/proxy/executor/responses_bridge_test.go::TestHandleClaudeMessagesStream_ResponsesClient
#[tokio::test]
async fn claude_messages_stream_answers_a_responses_client() {
    let upstream_stream = [
        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"model\":\"claude-x\"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"hi\"}}\n\n",
        "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"}}\n\n",
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
    ]
    .concat();
    let upstream = mock(move |_, _| sse(upstream_stream.clone())).await;
    let request = exec(
        "claude",
        "claude-x",
        &upstream.url,
        ProviderFormat::Claude,
        ClientFormat::Responses,
        json!({"model":"claude-x","input":"hi","stream":true}),
        true,
    );
    let response = crate::ClaudeExecutor
        .execute(request)
        .await
        .unwrap_or_else(|error| panic!("handleClaudeMessagesStream: {error:?}"));
    let out = drain(response).await.0;
    assert!(
        !out.contains("chat.completion.chunk"),
        "Chat frames reached a Responses client:\n{out}"
    );
    assert!(
        out.contains("event: response.completed"),
        "two-hop stream never emitted response.completed:\n{out}"
    );
}

// go: internal/proxy/executor/responses_bridge_test.go::TestHandleClaudeMessages_TranslateRespRestoresToolNames
#[tokio::test]
async fn claude_messages_passthrough_restores_fitted_tool_names() {
    const LONG: &str = "mcp__server_name__action_detail_something_very_long_indeed_action_12345";
    const SHORT: &str = "mcp__server_name__action_detail_something_very_long_indeed_act_1";
    let finalizer = || -> crate::ClaudeFinalizer {
        std::sync::Arc::new(|_: &mut Value| crate::ClaudeFinish {
            tool_names: Some(HashMap::from([(SHORT.to_owned(), LONG.to_owned())])),
            headers: Vec::new(),
        })
    };
    let claude_client = |url: &str, stream: bool| {
        exec(
            "claude",
            "claude-sonnet-5",
            url,
            ProviderFormat::Claude,
            ClientFormat::Claude,
            json!({"model":"claude-sonnet-5","max_tokens":16,"messages":[{"role":"user","content":"hi"}],"stream":stream}),
            stream,
        )
    };

    // stream passthrough
    let streamed = [
        format!("event: content_block_start\ndata: {{\"type\":\"content_block_start\",\"index\":0,\"content_block\":{{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"{SHORT}\"}}}}\n\n"),
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n".to_owned(),
    ]
    .concat();
    let upstream = mock(move |_, _| sse(streamed.clone())).await;
    let response = crate::with_claude_finalizer(
        finalizer(),
        crate::ClaudeExecutor.execute(claude_client(&upstream.url, true)),
    )
    .await
    .expect("stream passthrough");
    let out = drain(response).await.0;
    assert!(!out.contains(SHORT), "the fitted name reached the client undecloaked:\n{out}");
    assert!(out.contains(LONG), "expected the caller's name {LONG:?} restored:\n{out}");

    // non-stream passthrough
    let document = format!(
        "{{\"content\":[{{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"{SHORT}\",\"input\":{{}}}}]}}"
    );
    let upstream =
        mock(move |_, _| Reply::new(200, document.clone()).header("content-type", "application/json")).await;
    let response = crate::with_claude_finalizer(
        finalizer(),
        crate::ClaudeExecutor.execute(claude_client(&upstream.url, false)),
    )
    .await
    .expect("non-stream passthrough");
    let out = drain(response).await.0;
    assert!(!out.contains(SHORT), "the fitted name reached the client undecloaked:\n{out}");
    assert!(out.contains(LONG), "expected the caller's name {LONG:?} restored:\n{out}");
}
