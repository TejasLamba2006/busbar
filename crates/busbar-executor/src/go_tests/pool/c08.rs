//! Batch of ported OpenCode tests.

use super::super::{
    exec::{drain, exec},
    support::{Reply, mock},
};
use crate::{Executor, providers::opencode::OpenCodeExecutor};
use busbar_core::ClientFormat;
use busbar_providers::registry::ProviderFormat;
use serde_json::{Value, json};

const CHAT_SSE: &str = "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"}}]}\n\ndata: [DONE]\n\n";
const RESPONSES_SSE: &str = "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"ok\"}\n\nevent: response.completed\ndata: {\"type\":\"response.completed\"}\n\n";

fn opencode_request(url: &str, model: &str, body: Value, stream: bool) -> crate::ExecRequest {
    exec(
        "opencode",
        model,
        url,
        ProviderFormat::OpenAi,
        ClientFormat::Chat,
        body,
        stream,
    )
}

// go: internal/proxy/executor/opencode_test.go::TestInjectReasoningContent
#[test]
fn injection_adds_reasoning_content_for_opencode_assistant() {
    let input = json!({
        "model":"deepseek-v4-flash-free",
        "messages":[
            {"role":"user","content":"hello"},
            {"role":"assistant","content":"hi there"}
        ]
    });
    let output = crate::transform_reasoning::inject_reasoning_content(
        &serde_json::to_vec(&input).unwrap(),
        "opencode",
    );
    let parsed: Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(parsed["messages"][1]["reasoning_content"], " ");
}

// go: internal/proxy/executor/opencode_test.go::TestInjectReasoningContent_StripsUnsupportedMessageReasoning
#[test]
fn injection_strips_unsupported_replayed_message_reasoning() {
    let input = json!({"model":"beam-free","messages":[
        {"role":"assistant","content":""},
        {"role":"tool","content":"result","reasoning":"stray"},
        {"role":"assistant","content":"","reasoning":"I should inspect the commit log","annotations":[]},
        {"role":"tool","content":"result"},
        {"role":"assistant","content":"","reasoning":{"effort":"high"}}
    ]});
    let output = crate::transform_reasoning::inject_reasoning_content(
        &serde_json::to_vec(&input).unwrap(),
        "opencode",
    );
    let parsed: Value = serde_json::from_slice(&output).unwrap();
    let messages = parsed["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 5);
    for (index, message) in messages.iter().enumerate() {
        assert!(message.get("reasoning").is_none(), "messages[{index}]: {message}");
        assert!(message.get("annotations").is_none(), "messages[{index}]: {message}");
    }
    assert_eq!(messages[2]["reasoning_content"], "I should inspect the commit log");
    assert_eq!(messages[4]["reasoning_content"], " ");
}

// go: internal/proxy/executor/opencode_test.go::TestForwardOpencode_StripsReplayedMessageReasoning
#[tokio::test]
async fn forwarding_strips_replayed_message_reasoning() {
    let upstream = mock(|_, _| Reply::new(200, CHAT_SSE).header("content-type", "text/event-stream")).await;
    let request = opencode_request(
        &upstream.url,
        "beam-free",
        json!({"model":"beam-free","messages":[
            {"role":"assistant","content":""},
            {"role":"tool","content":"result"},
            {"role":"assistant","content":"","reasoning":"planning git command","tool_calls":[{"id":"c1","type":"function","function":{"name":"bash","arguments":"{}"}}]},
            {"role":"tool","tool_call_id":"c1","content":"done"}
        ]}),
        false,
    );
    let response = OpenCodeExecutor.execute(request).await.expect("ForwardOpencode");
    assert_eq!(response.status, 200);
    let sent = upstream.requests()[0].json();
    let messages = sent["messages"].as_array().expect("messages array");
    assert!(messages.len() >= 3);
    assert!(messages.iter().all(|message| message.get("reasoning").is_none()));
    assert!(messages.iter().any(|message| {
        message["role"] == "assistant" && message["reasoning_content"] == "planning git command"
    }));
}

// go: internal/proxy/executor/opencode_test.go::TestForwardOpencode
#[tokio::test]
async fn forwarding_sends_v2_identity_and_fingerprint() {
    let upstream = mock(|_, _| Reply::new(200, r#"{"id":"msg_1","choices":[{"message":{"content":"ok"}}]}"#).header("content-type", "application/json")).await;
    let request = opencode_request(
        &upstream.url,
        "deepseek-v4-flash-free",
        json!({"model":"deepseek-v4-flash-free","messages":[{"role":"assistant","content":"previous"}]}),
        false,
    );
    let response = OpenCodeExecutor.execute(request).await.expect("ForwardOpencode");
    assert_eq!(response.status, 200);
    let sent = &upstream.requests()[0];
    assert_eq!(sent.header("authorization"), "Bearer public");
    assert_eq!(sent.header("x-opencode-client"), "cli");
    assert!(!sent.header("x-opencode-project").is_empty());
    assert_ne!(sent.header("x-opencode-project"), "global");
    let session = sent.header("x-opencode-session");
    assert!(session.starts_with("ses_"));
    assert_eq!(sent.header("x-opencode-session-id"), session);
    assert_eq!(sent.header("x-session-affinity"), session);
    assert_eq!(sent.header("x-session-id"), session);
    assert!(sent.header("x-opencode-request").is_empty());
    assert_eq!(sent.header("user-agent"), crate::providers::opencode::identity::DEFAULT_UA);
    let body = sent.json();
    assert_ne!(body["tool_choice"], "none");
    let names: Vec<&str> = body["tools"].as_array().unwrap().iter()
        .filter_map(|tool| tool["function"]["name"].as_str()).collect();
    for name in ["read", "shell"] {
        assert!(names.contains(&name), "missing v2 fingerprint tool {name}: {body}");
    }
    assert!(body.to_string().contains(r#""reasoning_content":" ""#), "body: {body}");
}

// go: internal/proxy/executor/opencode_test.go::TestForwardOpencode_HarnessBodyIsCanonicalizedForTheGate
#[tokio::test]
async fn forwarding_canonicalizes_harness_body_for_gate() {
    let upstream = mock(|_, _| Reply::new(200, CHAT_SSE).header("content-type", "text/event-stream")).await;
    let request = opencode_request(
        &upstream.url,
        "deepseek-v4-flash-free",
        json!({"model":"deepseek-v4-flash-free","messages":[{"role":"user","content":"hi"}],
            "tools":[
                {"type":"function","function":{"name":"Read","description":"caller Read"}},
                {"type":"function","function":{"name":"Task","description":"t","parameters":{"type":"object","properties":{"path":{"type":"string"}},"cache_control":{"type":"ephemeral"}}}}
            ],"tool_choice":{"type":"function","function":{"name":"Task"}},"parallel_tool_calls":false}),
        false,
    );
    let response = OpenCodeExecutor.execute(request).await.expect("ForwardOpencode");
    assert_eq!(response.status, 200);
    let sent = upstream.requests()[0].json();
    let tools = sent["tools"].as_array().expect("tools array");
    assert_eq!(tools.len(), 14, "two caller tools plus twelve gate placeholders");
    let mut names = std::collections::HashSet::new();
    for tool in tools {
        let function = tool.get("function").expect("function wrapper preserved");
        let name = function["name"].as_str().expect("function name");
        names.insert(name);
        assert_eq!(function["parameters"]["type"], "object", "tool {name}: {tool}");
    }
    for name in ["edit", "glob", "grep", "question", "read", "shell", "skill", "subagent", "webfetch", "websearch", "write", "execute", "f1", "f2"] {
        assert!(names.contains(name), "missing tool {name}: {sent}");
    }
    let system = sent["messages"][0]["content"].as_str().unwrap();
    assert!(system.starts_with("You are an AI agent running in OpenCode"));
    assert!(!system.contains("# Code Mode"));
    assert!(system.contains("inert placeholders"));
    assert_eq!(sent["tool_choice"], "required");
}

// go: internal/proxy/executor/opencode_test.go::TestForwardOpencode_MuseSpark_EdgeRelay
#[tokio::test]
async fn muse_spark_edge_relay_uses_responses_relay_headers() {
    // The relay travels with the client: the request is built for opencode.ai and the dial moves.
    let upstream = mock(|_, _| Reply::new(200, RESPONSES_SSE).header("content-type", "text/event-stream")).await;
    let mut request = opencode_request(
        "https://opencode.ai/zen/v1",
        "muse-spark-1.3-contributor-free",
        json!({"model":"muse-spark-1.3-contributor-free","input":"test"}),
        false,
    );
    request.conn_data.insert("relayUrl".into(), json!(upstream.url));
    let response = OpenCodeExecutor.execute(request).await.expect("ForwardOpencode");
    assert_eq!(response.status, 200);
    let sent = &upstream.requests()[0];
    assert_eq!(sent.header("x-relay-target"), "https://opencode.ai");
    assert_eq!(sent.header("x-relay-path"), "/inference/openai/v1/responses");
    assert_eq!(sent.path, "/", "the dial is the relay itself");
}

// go: internal/proxy/executor/opencode_test.go::TestForwardOpencodeGo_OpenAIRouting
#[tokio::test]
async fn go_paid_openai_lane_keeps_caller_key_and_v1_identity() {
    let upstream = mock(|_, _| Reply::new(200, r#"{"id":"msg_1","choices":[{"message":{"content":"hello"}}]}"#).header("content-type", "application/json")).await;
    let mut request = exec("opencode-go", "glm-5.2", &upstream.url, ProviderFormat::OpenAi, ClientFormat::Chat,
        json!({"model":"glm-5.2","messages":[{"role":"user","content":"hi"}]}), false);
    request.credential = "secret-go-key".into();
    request.upstream.auth_header = Some("Authorization".into());
    let response = OpenCodeExecutor.execute(request).await.expect("ForwardOpencodeGo");
    assert_eq!(response.status, 200);
    let sent = &upstream.requests()[0];
    assert_eq!(sent.header("authorization"), "Bearer secret-go-key");
    assert_eq!(sent.header("user-agent"), crate::providers::opencode::identity::DEFAULT_V1_UA);
}

// go: internal/proxy/executor/opencode_test.go::TestForwardOpencode_MuseSparkResponsesRouting
#[tokio::test]
async fn muse_spark_free_model_routes_to_responses_lane() {
    let upstream = mock(|_, _| Reply::new(200, RESPONSES_SSE).header("content-type", "text/event-stream")).await;
    let request = opencode_request(&format!("{}/zen/v1/chat/completions", upstream.url), "muse-spark-1.2-contributor-free",
        json!({"model":"muse-spark-1.2-contributor-free","messages":[{"role":"user","content":"2+2?"}],"reasoning_effort":"max"}), false);
    let response = OpenCodeExecutor.execute(request).await.expect("ForwardOpencode Muse Spark");
    assert_eq!(response.status, 200);
    let sent = &upstream.requests()[0];
    assert!(sent.path.ends_with("/inference/openai/v1/responses"), "path {:?}", sent.path);
    assert!(sent.json()["input"].is_array(), "body {}", sent.json());
}

// go: internal/proxy/executor/opencode_test.go::TestForwardOpencode_MuseSpark13_ResponsesRouting
#[tokio::test]
async fn muse_spark_13_free_model_routes_to_responses_lane() {
    let upstream = mock(|_, _| Reply::new(200, RESPONSES_SSE).header("content-type", "text/event-stream")).await;
    let request = opencode_request(&format!("{}/chat/completions", upstream.url), "oc/muse-spark-1.3-contributor-free",
        json!({"model":"oc/muse-spark-1.3-contributor-free","messages":[{"role":"user","content":"hi"}],"stream":false}), false);
    let response = OpenCodeExecutor.execute(request).await.expect("ForwardOpencode 1.3");
    assert_eq!(response.status, 200);
    let sent = &upstream.requests()[0];
    assert!(sent.path.ends_with("/responses"), "path {:?}", sent.path);
    assert_eq!(sent.json()["model"], "muse-spark-1.3-contributor-free");
}

// go: internal/proxy/executor/opencode_test.go::TestForwardOpencodeGo_MuseSparkResponsesRouting
#[tokio::test]
async fn go_paid_muse_spark_uses_keyed_responses_lane() {
    let upstream = mock(|_, _| Reply::new(200, RESPONSES_SSE).header("content-type", "text/event-stream")).await;
    let mut request = exec("opencode-go", "muse-spark-1.2-contributor", &format!("{}/zen/go/v1/chat/completions", upstream.url),
        ProviderFormat::OpenAi, ClientFormat::Chat,
        json!({"model":"muse-spark-1.2-contributor","messages":[{"role":"user","content":"hi"}]}), false);
    request.credential = "secret-go-key".into();
    request.upstream.auth_header = Some("Authorization".into());
    let response = OpenCodeExecutor.execute(request).await.expect("ForwardOpencodeGo");
    assert_eq!(response.status, 200);
    let sent = &upstream.requests()[0];
    assert!(sent.path.ends_with("/zen/go/v1/responses"), "path {:?}", sent.path);
    assert_eq!(sent.header("user-agent"), crate::providers::opencode::identity::DEFAULT_V1_UA);
}

// go: internal/proxy/executor/opencode_test.go::TestForwardOpencodeGo_SpaceBunnyFreeTakesInferenceGate
#[tokio::test]
async fn go_space_bunny_free_uses_keyless_inference_gate() {
    let upstream = mock(|_, _| Reply::new(200, CHAT_SSE).header("content-type", "text/event-stream")).await;
    let mut request = exec("opencode-go", "opencode-go/space-bunny-free", &format!("{}/zen/go/v1/chat/completions", upstream.url),
        ProviderFormat::OpenAi, ClientFormat::Chat,
        json!({"model":"opencode-go/space-bunny-free","messages":[{"role":"user","content":"hi"}]}), false);
    request.credential = "secret-go-key".into();
    let response = OpenCodeExecutor.execute(request).await.expect("ForwardOpencodeGo");
    assert_eq!(response.status, 200);
    let sent = &upstream.requests()[0];
    assert!(sent.path.ends_with("/inference/openai/v1/chat/completions"), "path {:?}", sent.path);
    assert_eq!(sent.header("authorization"), "Bearer public");
    assert_eq!(sent.header("user-agent"), crate::providers::opencode::identity::DEFAULT_UA);
    assert_eq!(sent.header("x-opencode-client"), "cli");
    assert_eq!(sent.json()["model"], "space-bunny-free");
}

// go: internal/proxy/executor/opencode_test.go::TestForwardOpencodeGo_GeminiWire
#[tokio::test]
async fn go_gemini_wire_uses_gemini_endpoint_and_api_key() {
    let upstream = mock(|_, _| Reply::new(200, r#"{"candidates":[{"content":{"parts":[{"text":"Hello from Gemini 4 Argon on OpenCode Go"}],"role":"model"},"finishReason":"STOP","index":0}],"usageMetadata":{"promptTokenCount":5,"candidatesTokenCount":8,"totalTokenCount":13}}"#).header("content-type", "application/json")).await;
    let mut request = exec("opencode-go", "gemini-4-argon-contributor", &format!("{}/inference/go/v1/models", upstream.url),
        ProviderFormat::GeminiNative, ClientFormat::Chat,
        json!({"model":"opencode-go/gemini-4-argon-contributor","messages":[{"role":"user","content":"hi"}]}), false);
    request.credential = "test-goog-key".into();
    let response = OpenCodeExecutor.execute(request).await.expect("ForwardOpencodeGo Gemini");
    assert_eq!(response.status, 200);
    let sent = &upstream.requests()[0];
    assert!(sent.path.contains("/gemini-4-argon-contributor:generateContent"), "path {:?}", sent.path);
    assert_eq!(sent.header("x-goog-api-key"), "test-goog-key");
    let body = drain(response).await.0;
    assert!(body.contains("Hello from Gemini 4 Argon on OpenCode Go"), "body: {body}");
}

// go: internal/proxy/executor/opencode_test.go::TestForwardOpencode_MuseSpark_OCPrefix
#[tokio::test]
async fn muse_spark_oc_prefix_keeps_responses_routing() {
    let upstream = mock(|_, _| Reply::new(200, RESPONSES_SSE).header("content-type", "text/event-stream")).await;
    let request = opencode_request(&format!("{}/chat/completions", upstream.url), "oc/muse-spark-1.3-contributor-free",
        json!({"model":"oc/muse-spark-1.3-contributor-free","messages":[{"role":"user","content":"hi"}]}), false);
    let response = OpenCodeExecutor.execute(request).await.expect("ForwardOpencode OC prefix");
    assert_eq!(response.status, 200);
    assert!(upstream.requests()[0].path.ends_with("/responses"));
}

// go: internal/proxy/executor/opencode_test.go::TestForwardOpencode_StableSessionPerConnection
#[tokio::test]
async fn free_lane_reuses_stable_session_for_connection() {
    let upstream = mock(|_, _| Reply::new(200, r#"{"id":"msg_1","choices":[{"message":{"content":"ok"}}]}"#).header("content-type", "application/json")).await;
    let mut request = opencode_request(&upstream.url, "deepseek-v4-flash-free",
        json!({"model":"deepseek-v4-flash-free","messages":[{"role":"user","content":"hi"}]}), false);
    request.connection_id = "opencode-c08-stable-session-unique".into();
    for _ in 0..2 {
        let response = OpenCodeExecutor.execute(request.clone()).await.expect("ForwardOpencode");
        assert_eq!(response.status, 200);
    }
    let requests = upstream.requests();
    assert_eq!(requests.len(), 2);
    let first = requests[0].header("x-opencode-session");
    assert!(!first.is_empty());
    assert_eq!(requests[1].header("x-opencode-session"), first);
    assert!(crate::providers::opencode::identity::is_canonical_session(first));
}

// go: internal/proxy/executor/opencode_test.go::TestForwardOpencode_DropsCallerToolChoiceNone
#[tokio::test]
async fn free_lane_drops_tool_choice_none() {
    let upstream = mock(|_, _| Reply::new(200, CHAT_SSE).header("content-type", "text/event-stream")).await;
    let request = opencode_request(&upstream.url, "deepseek-v4-flash-free",
        json!({"model":"deepseek-v4-flash-free","messages":[{"role":"user","content":"hi"}],"tool_choice":"none"}), false);
    let response = OpenCodeExecutor.execute(request).await.expect("ForwardOpencode");
    assert_eq!(response.status, 200);
    assert!(upstream.requests()[0].json().get("tool_choice").is_none());
}
