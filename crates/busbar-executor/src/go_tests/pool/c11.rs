//! Batch of ported Go tests.

use super::super::{exec::exec, support::{Reply, mock, mock_fixed}};
use crate::{ClaudeExecutor, ExecBody, Executor, OpenAiExecutor, providers::{chatgpt::ChatGptExecutor, codex::CodexExecutor, commandcode::CommandCodeExecutor, deepseek::DeepseekExecutor, nvidia::NvidiaExecutor, opencode::OpenCodeExecutor, windsurf::{WindsurfExecutor, codec}, workbuddy::WorkBuddyExecutor}};
use busbar_core::ClientFormat;
use busbar_providers::registry::ProviderFormat;
use serde_json::{Value, json};

// go: internal/proxy/executor/zz_chatgpt_workbuddy_gap_test.go::TestChatGptPlanScopeGate
#[tokio::test]
async fn chatgpt_scope_grant_flag_and_scope_list_are_honored() {
    for (name, conn_data, granted) in [
        ("granted flag", json!({"planScopeGranted":true}), true),
        ("scope list", json!({"scopes":["openid","chatgpt.tokens.use.direct"]}), true),
        ("missing scope", json!({"scopes":["openid","email"]}), false),
        ("missing data", json!({}), false),
    ] {
        let upstream = mock_fixed(200, "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"r1\",\"status\":\"completed\"}}\n\n").await;
        let mut request = exec("chatgpt", "gpt-6.2-sol", &upstream.url, ProviderFormat::OpenAiResponses, ClientFormat::Responses, json!({"model":"gpt-6.2-sol","input":[]}), true);
        request.conn_data = conn_data.as_object().unwrap().clone();
        let result = ChatGptExecutor.execute(request).await;
        assert_eq!(result.is_ok(), granted, "{name}");
        assert_eq!(upstream.hits(), usize::from(granted), "{name}");
    }
}

// go: internal/proxy/executor/zz_chatgpt_workbuddy_gap_test.go::TestChatGptWorkBuddyLanesRegistered
#[tokio::test]
async fn chatgpt_and_workbuddy_resolve_to_their_own_executors() {
    // `executor_for` never fails (it falls back to the generic lane), so registration is shown by
    // behaviour only the dedicated executors have: ChatGPT refuses a token without the plan scope,
    // WorkBuddy stamps its attribution headers.
    let upstream = mock_fixed(200, "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\ndata: [DONE]\n\n").await;
    let chatgpt = exec("chatgpt", "gpt-6.2-sol", &upstream.url, ProviderFormat::OpenAiResponses, ClientFormat::Responses, json!({"model":"gpt-6.2-sol","input":[]}), true);
    assert!(
        matches!(crate::registry::executor_for("chatgpt").execute(chatgpt).await, Err(busbar_core::Error::Upstream { status: 403, .. })),
        "no dedicated executor registered for chatgpt"
    );
    assert_eq!(upstream.hits(), 0);
    let workbuddy = exec("workbuddy", "m", &upstream.url, ProviderFormat::OpenAi, ClientFormat::Chat, json!({"model":"m","messages":[{"role":"user","content":"hi"}]}), true);
    crate::registry::executor_for("workbuddy").execute(workbuddy).await.expect("workbuddy executor");
    let seen = &upstream.requests()[0];
    assert!(!seen.header("x-conversation-id").is_empty(), "no dedicated executor registered for workbuddy");
}

// go: internal/proxy/executor/zz_chatgpt_workbuddy_gap_test.go::TestChatGptPlanScopeGateRefusal
#[tokio::test]
async fn chatgpt_plan_scope_refuses_without_forwarding() {
    let upstream = mock_fixed(200, "").await;
    let request = exec(
        "chatgpt",
        "gpt-6.2-sol",
        &upstream.url,
        ProviderFormat::OpenAiResponses,
        ClientFormat::Responses,
        json!({"model":"gpt-6.2-sol","input":[]}),
        true,
    );
    let error = match ChatGptExecutor.execute(request).await {
        Ok(_) => panic!("request without plan scope was accepted"),
        Err(error) => error,
    };
    match &error {
        busbar_core::Error::Upstream { status: 403, body } => {
            assert!(body.contains("ChatGPT plan usage has not been authorized"), "unexpected refusal: {body}");
        }
        other => panic!("refusal must carry 403: {other:?}"),
    }
    assert!(error.to_string().contains("403"), "refusal must carry 403: {error}");
    assert_eq!(upstream.hits(), 0);
}

// go: internal/proxy/executor/zz_chatgpt_workbuddy_gap_test.go::TestPrepareChatGptBody
// go: internal/proxy/executor/zz_chatgpt_workbuddy_gap_test.go::TestPrepareChatGptBodyRejectsUnsupportedTool
#[tokio::test]
async fn chatgpt_request_is_shaped_and_rejects_unsupported_tools() {
    let upstream = mock(|_, _| Reply::new(200, "data: {\"type\":\"response.output_text.delta\",\"delta\":\"ok\"}\n\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"r1\",\"status\":\"completed\"}}\n\n").header("content-type", "text/event-stream")).await;
    let mut request = exec(
        "chatgpt",
        "gpt-6.2-sol",
        &upstream.url,
        ProviderFormat::OpenAiResponses,
        ClientFormat::Responses,
        json!({"model":"gpt-6.2-sol","stream":false,"temperature":0.7,"max_output_tokens":1024,"metadata":{"x":1},"_internal":"drop","input":[{"type":"message","role":"system","content":[{"type":"input_text","text":"be nice"}]},{"type":"message","role":"user","content":[{"type":"input_text","text":"hi"}]}],"tools":[{"type":"function","name":"f","parameters":{"type":"object"}},{"type":"web_search"}]}),
        true,
    );
    request.conn_data.insert("planScopeGranted".into(), json!(true));
    let response = ChatGptExecutor.execute(request).await.unwrap();
    let sent = upstream.requests().remove(0).json();
    assert!(sent.get("temperature").is_none());
    assert!(sent.get("max_output_tokens").is_none());
    assert!(sent.get("metadata").is_none());
    assert!(sent.get("_internal").is_none());
    assert_eq!(sent["stream"], true);
    assert_eq!(sent["store"], false);
    assert_eq!(sent["input"][0]["type"], "additional_tools");
    assert_eq!(sent["input"][1]["role"], "developer");
    assert!(!sent.to_string().contains(r#""role":"system""#), "system role must become developer: {sent}");
    assert_eq!(sent["tools"][0]["type"], "web_search");
    assert!(matches!(response.body, ExecBody::Stream(_)));

    let mut rejected = exec(
        "chatgpt",
        "gpt-6.2-sol",
        &upstream.url,
        ProviderFormat::OpenAiResponses,
        ClientFormat::Responses,
        json!({"model":"gpt-6.2-sol","input":[],"tools":[{"type":"code_interpreter"}]}),
        true,
    );
    rejected.conn_data.insert("planScopeGranted".into(), json!(true));
    assert!(matches!(ChatGptExecutor.execute(rejected).await, Err(busbar_core::Error::BadRequest(_))));
    assert_eq!(upstream.hits(), 1);
}

// go: internal/proxy/executor/zz_chatgpt_workbuddy_gap_test.go::TestWorkBuddyAttributionHeadersStablePerTurn
// go: internal/proxy/executor/zz_chatgpt_workbuddy_gap_test.go::TestSanitizeWorkBuddyBody
#[tokio::test]
async fn workbuddy_repairs_body_and_keeps_turn_attribution_stable() {
    let upstream = mock_fixed(200, "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\ndata: [DONE]\n\n").await;
    let make_request = |text: &str| exec(
        "workbuddy",
        "m",
        &upstream.url,
        ProviderFormat::OpenAi,
        ClientFormat::Chat,
        json!({"model":"m","max_completion_tokens":2048,"messages":[{"role":"developer","content":"You are Codex CLI"},{"role":"user","content":text}]}),
        true,
    );
    for text in ["hello", "hello", "other"] {
        let response = WorkBuddyExecutor.execute(make_request(text)).await.unwrap();
        assert!(matches!(response.body, ExecBody::Stream(_)));
    }
    let requests = upstream.requests();
    assert_eq!(requests.len(), 3);
    let body = requests[0].json();
    assert!(body.get("max_completion_tokens").is_none());
    assert_eq!(body["max_tokens"], 2048);
    let messages = body["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 2, "developer already became the system turn: {body}");
    assert_eq!(body["messages"][0]["role"], "system");
    assert_eq!(body["messages"][1]["role"], "user");
    assert!(!body.to_string().contains("Codex CLI"));
    let headers = &requests[0].headers;
    let conversation = headers.get("x-conversation-id").and_then(|v| v.to_str().ok()).unwrap();
    assert_eq!(conversation.len(), 32);
    assert_eq!(headers.get("x-request-id"), headers.get("x-conversation-message-id"));
    assert_eq!(headers.get("x-conversation-request-id"), requests[1].headers.get("x-conversation-request-id"));
    assert_ne!(headers.get("x-request-id"), requests[1].headers.get("x-request-id"));
    assert_eq!(headers.get("x-conversation-id"), requests[1].headers.get("x-conversation-id"), "conversation id drifted");
    assert_ne!(headers.get("x-conversation-id"), requests[2].headers.get("x-conversation-id"), "distinct conversations must not share an id");

    // A body with no system turn gains the default one.
    let bare = exec("workbuddy", "m", &upstream.url, ProviderFormat::OpenAi, ClientFormat::Chat, json!({"model":"m","messages":[{"role":"user","content":"hi"}]}), true);
    WorkBuddyExecutor.execute(bare).await.unwrap();
    let padded = upstream.requests().pop().unwrap().json();
    assert_eq!(padded["messages"].as_array().unwrap().len(), 2, "default system prepended: {padded}");
    assert_eq!(padded["messages"][0]["role"], "system");
}

// go: internal/proxy/executor/zz_chatgpt_workbuddy_gap_test.go::TestSanitizeWorkBuddyToolChoice
// go: internal/proxy/executor/zz_chatgpt_workbuddy_gap_test.go::TestFitWorkBuddySchema
#[tokio::test]
async fn workbuddy_normalizes_tool_choice_and_schema_before_send() {
    let upstream = mock_fixed(200, "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\ndata: [DONE]\n\n").await;
    for (choice, expected) in [(json!("none"), None), (json!("auto"), Some("auto")), (json!("required"), Some("required")), (json!({"type":"function","function":{"name":"search"}}), Some("search")), (json!({"type":"magic"}), None)] {
        let request = exec("workbuddy", "m", &upstream.url, ProviderFormat::OpenAi, ClientFormat::Chat, json!({"model":"m","messages":[{"role":"user","content":"find"}],"tool_choice":choice,"tools":[{"type":"function","function":{"name":"f","parameters":{"type":"object","items":[{"type":"string"},{"type":"number"}],"properties":{"mode":{"enum":["a",1,true,null]}}}}}]}), true);
        WorkBuddyExecutor.execute(request).await.unwrap();
        let body = upstream.requests().pop().unwrap().json();
        if let Some(expected) = expected {
            assert_eq!(body["tool_choice"], expected);
        } else {
            assert!(body.get("tool_choice").is_none());
            if choice == "none" {
                assert!(body.get("tools").is_none());
            }
            continue;
        }
        let parameters = &body["tools"][0]["function"]["parameters"];
        assert!(parameters["items"]["anyOf"].is_array());
        assert!(parameters["properties"]["mode"]["anyOf"].is_array());
        assert!(parameters["properties"]["mode"].get("enum").is_none());
    }
}

// go: internal/proxy/executor/zed_tool_result_test.go::TestToolResultCarriesIsError
#[test]
fn zed_tool_results_always_include_error_flag() {
    let body = br#"{"model":"claude-haiku-5-5","messages":[{"role":"user","content":"list"},{"role":"assistant","content":"","tool_calls":[{"id":"call_1","type":"function","function":{"name":"ls","arguments":"{}"}},{"id":"call_2","type":"function","function":{"name":"pwd","arguments":"{}"}}]},{"role":"tool","tool_call_id":"call_1","content":"a.txt\\nb.txt"},{"role":"tool","tool_call_id":"call_2","content":"boom","is_error":true}],"tools":[{"type":"function","function":{"name":"ls","description":"list","parameters":{"type":"object"}}}]}"#;
    let out = crate::claude_messages::ensure_claude_messages_for(body, "anthropic", "claude-haiku-5-5");
    let parsed: Value = serde_json::from_slice(&out).unwrap();
    let results = parsed["messages"].as_array().unwrap().iter().flat_map(|message| message["content"].as_array().into_iter().flatten()).filter(|block| block["type"] == "tool_result").collect::<Vec<_>>();
    assert_eq!(results.len(), 2);
    assert_eq!(results[0]["is_error"], false);
    assert_eq!(results[1]["is_error"], true);
}

// go: internal/proxy/executor/windsurf_test.go::TestForwardWindsurf_StreamsGRPCWeb
// go: internal/proxy/executor/windsurf_test.go::TestForwardWindsurf_NonStream
#[tokio::test]
async fn windsurf_decodes_frames_and_reports_usage_for_both_modes() {
    let trailer = |text: &str| {
        let mut frame = vec![0x80];
        frame.extend_from_slice(&(text.len() as u32).to_be_bytes());
        frame.extend_from_slice(text.as_bytes());
        frame
    };
    let mut payload = codec::content_frame("Hel").to_vec();
    payload.extend_from_slice(&codec::content_frame("lo"));
    payload.extend_from_slice(&codec::done_frame(5, 7));
    payload.extend_from_slice(&trailer("grpc-status: 0"));
    let upstream = mock(move |_, _| Reply::new(200, payload.clone()).header("content-type", "application/grpc-web+proto")).await;
    let mut request = exec("windsurf", "m", &upstream.url, ProviderFormat::OpenAi, ClientFormat::Chat, json!({"model":"claude-opus-4.7-max","messages":[{"role":"user","content":"hi"}]}), true);
    request.credential = "ws-key".into();
    let response = WindsurfExecutor.execute(request).await.unwrap();
    let ExecBody::Stream(mut stream) = response.body else { panic!("expected stream") };
    use futures::StreamExt;
    let mut output = Vec::new();
    while let Some(chunk) = stream.next().await { output.extend_from_slice(&chunk.unwrap()); }
    let output = String::from_utf8(output).unwrap();
    for expected in [r#""role":"assistant""#, r#""content":"Hel""#, r#""content":"lo""#, r#""finish_reason":"stop""#, r#""total_tokens":12"#, "data: [DONE]"] {
        assert!(output.contains(expected), "missing {expected:?}: {output}");
    }
    let request = &upstream.requests()[0];
    assert_eq!(request.headers.get("content-type").unwrap(), "application/grpc-web+proto");
    assert_eq!(request.headers.get("authorization").unwrap(), "Bearer ws-key");
    assert_eq!(request.headers.get("x-grpc-web").unwrap(), "1");
    assert_eq!(request.body[0], 0);
    assert_eq!(u32::from_be_bytes(request.body[1..5].try_into().unwrap()) as usize, request.body.len() - 5);
    assert!(request.body.windows(b"claude-opus-4-7-max".len()).any(|part| part == b"claude-opus-4-7-max"));
    assert!(!request.body.windows(b"claude-opus-4.7-max".len()).any(|part| part == b"claude-opus-4.7-max"));
    assert!(request.body.windows(2).any(|part| part == b"hi"));
    let mut payload = codec::content_frame("Hello").to_vec();
    payload.extend_from_slice(&codec::content_frame(" world"));
    payload.extend_from_slice(&codec::done_frame(3, 9));
    payload.extend_from_slice(&trailer("grpc-status: 0"));
    let upstream = mock(move |_, _| Reply::new(200, payload.clone()).header("content-type", "application/grpc-web+proto")).await;
    let response = WindsurfExecutor.execute(exec("windsurf", "m", &upstream.url, ProviderFormat::OpenAi, ClientFormat::Chat, json!({"model":"gpt-5.4-medium","messages":[{"role":"user","content":"hi"}]}), false)).await.unwrap();
    let ExecBody::Buffered(bytes) = response.body else { panic!("expected aggregated completion") };
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["object"], "chat.completion");
    assert_eq!(body["choices"][0]["message"]["content"], "Hello world");
    assert_eq!(body["choices"][0]["finish_reason"], "stop");
    assert_eq!(body["usage"]["prompt_tokens"], 3);
    assert_eq!(body["usage"]["completion_tokens"], 9);
    assert_eq!(body["usage"]["total_tokens"], 12);
    assert_eq!(upstream.requests()[0].body[0], 0);
}

// go: internal/proxy/executor/zz_chatgpt_workbuddy_gap_test.go::TestRepairWorkBuddyHistoryMergesAdjacentAssistants
#[tokio::test]
async fn workbuddy_merges_adjacent_assistant_turns_before_forwarding() {
    let upstream = mock_fixed(200, "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\ndata: [DONE]\n\n").await;
    let request = exec("workbuddy", "m", &upstream.url, ProviderFormat::OpenAi, ClientFormat::Chat, json!({"model":"m","tools":[{"type":"function","function":{"name":"read","parameters":{"type":"object"}}}],"messages":[{"role":"user","content":"go"},{"role":"assistant","content":"thinking"},{"role":"assistant","tool_calls":[{"id":"c1","type":"function","function":{"name":"read","arguments":"{}"}}]},{"role":"tool","tool_call_id":"c1","content":"ok"},{"role":"assistant","content":"done"}]}), true);
    WorkBuddyExecutor.execute(request).await.unwrap();
    let body = upstream.requests()[0].json();
    let messages = body["messages"].as_array().unwrap();
    assert!(messages.len() < 5, "history not repaired: {messages:?}");
    let tool_turn = messages.iter().find(|message| message["tool_calls"].is_array()).unwrap();
    assert!(tool_turn["content"].as_str().unwrap_or_default().contains("thinking"));
    let last = messages.last().unwrap();
    assert_eq!(last["role"], "assistant");
    assert!(last["tool_calls"].is_array());
    assert!(last["content"].as_str().unwrap_or_default().contains("done"));
}

// go: internal/proxy/executor/wire_body_determinism_test.go::TestWireBodiesAreDeterministic
#[tokio::test]
async fn wire_body_serialization_is_deterministic() {
    #[derive(Clone, Copy)]
    enum Lane { CommandCode, OpenCode, Codex, OpenAi, Claude, Deepseek, Nvidia }

    let response_body = r#"{"id":"c1","choices":[{"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}]}"#;
    let responses_body = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"ok\"}\n\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"r1\",\"status\":\"completed\",\"output\":[]}}\n\n";
    let claude_body = r#"{"type":"message","id":"m1","role":"assistant","model":"claude-sonnet-4-5","content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":1}}"#;
    let cases = [
        ("commandcode params body", Lane::CommandCode, "commandcode-go", "m", ClientFormat::Chat, ProviderFormat::OpenAi, json!({"model":"m","threadId":"thread-fixed","memory":"","config":{"workingDir":"/"},"params":{"messages":[{"role":"user","content":"hi"}],"stream":true,"temperature":0.5,"top_p":0.9}}), "params"),
        ("muse-spark responses body", Lane::OpenCode, "opencode-go", "muse-spark-1.3-contributor", ClientFormat::Responses, ProviderFormat::OpenAiResponses, json!({"model":"muse-spark-1.3-contributor","input":[{"role":"user","content":"hi"}],"stream":true,"store":false,"reasoning_effort":"high"}), "input"),
        ("codex responses body from chat completions", Lane::Codex, "codex", "gpt-6.1-sol", ClientFormat::Chat, ProviderFormat::OpenAiResponses, json!({"model":"gpt-6.1-sol","messages":[{"role":"system","content":"You are a helpful assistant."},{"role":"user","content":"Hello"}],"tools":[{"type":"function","function":{"name":"Read","description":"read file","parameters":{"type":"object","properties":{"path":{"type":"string"}}}}}]}), "input"),
        ("codex responses body from responses input", Lane::Codex, "codex", "gpt-5.3-codex", ClientFormat::Responses, ProviderFormat::OpenAiResponses, json!({"model":"gpt-5.3-codex","stream":true,"store":false,"input":[{"type":"message","role":"user","content":[{"type":"input_text","text":"ping"}]}]}), "input"),
        ("openai renameMaxTokensBody", Lane::OpenAi, "openai", "gpt-4o", ClientFormat::Chat, ProviderFormat::OpenAi, json!({"model":"gpt-4o","messages":[{"role":"user","content":"hello"}],"max_tokens":100,"temperature":0.7,"top_p":1}), "max_completion_tokens"),
        ("claude ensureMessagesFor", Lane::Claude, "claude", "claude-sonnet-4-5", ClientFormat::Chat, ProviderFormat::Claude, json!({"messages":[{"role":"system","content":"You are helpful"},{"role":"user","content":"hi"}],"model":"claude-sonnet-4-5","max_tokens":1024,"tools":[{"type":"function","function":{"name":"test","description":"desc","parameters":{"type":"object"}}}],"reasoning_effort":"high"}), "messages"),
        ("deepseek NormalizeDeepSeekThinkingToolChoice", Lane::Deepseek, "deepseek", "deepseek-chat", ClientFormat::Chat, ProviderFormat::OpenAi, json!({"model":"deepseek-chat","messages":[{"role":"user","content":"hi"}],"tools":[{"type":"function","function":{"name":"test"}}],"tool_choice":{"type":"function","function":{"name":"test"}}}), "tool_choice"),
        ("nvidia sanitizeNIMBody", Lane::Nvidia, "nvidia", "meta/llama-3.1-70b-instruct", ClientFormat::Chat, ProviderFormat::OpenAi, json!({"model":"meta/llama-3.1-70b-instruct","messages":[{"role":"assistant","reasoning":"thought","content":"answer"},{"role":"user","content":"hi"}],"temperature":0.5,"top_p":0.9}), "reasoning_content"),
    ];

    for (name, lane, provider, model, client_format, upstream_format, body, want_key) in cases {
        let response = match lane {
            Lane::CommandCode => "data: [DONE]\n\n",
            Lane::OpenCode | Lane::Codex => responses_body,
            Lane::Claude => claude_body,
            Lane::OpenAi | Lane::Deepseek | Lane::Nvidia => response_body,
        };
        let upstream = mock_fixed(200, response).await;
        for _ in 0..20 {
            // Streamed, as the mock answers without a completion that a buffered reply would refuse.
            let mut request = exec(provider, model, &upstream.url, upstream_format, client_format, body.clone(), matches!(lane, Lane::OpenCode | Lane::CommandCode));
            request.session_id = "wire-body-determinism-c11".into();
            let result = match lane {
                Lane::CommandCode => CommandCodeExecutor.execute(request).await,
                Lane::OpenCode => OpenCodeExecutor.execute(request).await,
                Lane::Codex => CodexExecutor.execute(request).await,
                Lane::OpenAi => OpenAiExecutor.execute(request).await,
                Lane::Claude => ClaudeExecutor.execute(request).await,
                Lane::Deepseek => DeepseekExecutor.execute(request).await,
                Lane::Nvidia => NvidiaExecutor.execute(request).await,
            };
            let response = result.unwrap_or_else(|error| panic!("{name}: {error}"));
            let (_, failed) = super::super::exec::drain(response).await;
            assert!(!failed, "{name}: response stream failed");
        }
        let requests = upstream.requests();
        assert!(requests.len() == 20, "{name}: got {} requests", requests.len());
        let first = &requests[0].body;
        assert!(first.windows(want_key.len() + 2).any(|window| window == format!("\"{want_key}\"").as_bytes()), "{name}: body lacks {want_key}: {}", String::from_utf8_lossy(first));
        assert!(requests[1..].iter().all(|request| request.body == *first), "{name}: serialized bytes changed across identical calls");
    }
}


// go: internal/proxy/executor/windsurf_test.go::TestForwardWindsurf_UpstreamError
#[tokio::test]
async fn windsurf_preserves_upstream_error_status_and_body() {
    let upstream = mock_fixed(400, r#"{"error":{"message":"bad model"}}"#).await;
    let mut request = exec("windsurf", "x", &upstream.url, ProviderFormat::OpenAi, ClientFormat::Chat, json!({"model":"x","stream":true,"messages":[{"role":"user","content":"hi"}]}), true);
    request.credential = "ws-key".into();
    let error = match WindsurfExecutor.execute(request).await {
        Ok(_) => panic!("upstream error status was accepted"),
        Err(error) => error,
    };
    assert!(matches!(error, busbar_core::Error::Upstream { status: 400, body } if body.contains("bad model")));
}

async fn workbuddy_turn(client: ClientFormat, body: Value, sse: &'static str) -> (Value, Value) {
    let upstream = mock_fixed(200, sse).await;
    let req = exec("workbuddy", "m", &upstream.url, ProviderFormat::OpenAi, client, body, false);
    let response = WorkBuddyExecutor.execute(req).await.expect("workbuddy turn");
    let ExecBody::Buffered(bytes) = response.body else { panic!("expected a buffered answer") };
    let sent = serde_json::from_slice(&upstream.requests()[0].body).unwrap();
    (sent, serde_json::from_slice(&bytes).unwrap())
}

const WORKBUDDY_TEXT: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\ndata: [DONE]\n\n";

#[tokio::test]
async fn workbuddy_gives_a_tool_without_parameters_an_empty_schema() {
    let body = json!({"model":"m","messages":[{"role":"user","content":"hi"}],"tools":[{"type":"function","function":{"name":"now"}}]});
    let (sent, _) = workbuddy_turn(ClientFormat::Chat, body, WORKBUDDY_TEXT).await;
    assert_eq!(sent["tools"][0]["function"]["parameters"]["type"], "object");
}

#[tokio::test]
async fn workbuddy_sends_a_messages_client_upstream_as_chat() {
    let body = json!({"model":"m","max_tokens":20,"messages":[{"role":"user","content":"hi"}],
        "tools":[{"name":"get_time","description":"time","input_schema":{"type":"object","properties":{}}}]});
    let (sent, _) = workbuddy_turn(ClientFormat::Claude, body, WORKBUDDY_TEXT).await;
    assert_eq!(sent["tools"][0]["function"]["name"], "get_time");
}

#[tokio::test]
async fn workbuddy_keeps_tool_calls_when_it_folds_the_stream() {
    let sse = "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"now\",\"arguments\":\"{}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\ndata: [DONE]\n\n";
    let body = json!({"model":"m","messages":[{"role":"user","content":"hi"}]});
    let (_, answer) = workbuddy_turn(ClientFormat::Chat, body, sse).await;
    assert_eq!(answer["choices"][0]["message"]["tool_calls"][0]["function"]["name"], "now");
}

#[test]
fn a_tool_turn_closed_with_stop_is_relayed_as_tool_calls() {
    let stream = "data: {\"choices\": [{\"delta\": {\"tool_calls\": [{\"index\": 0, \"id\": \"c\", \"function\": {\"name\": \"now\"}}]}}]}\n\ndata: {\"choices\": [{\"index\": 0, \"delta\": {}, \"finish_reason\": \"stop\"}]}\n\ndata: [DONE]\n\n";
    let (out, result) = crate::go_tests::support::copy(vec![Ok(stream.as_bytes().to_vec())]);
    assert!(result.is_ok());
    assert!(out.contains(r#""finish_reason":"tool_calls""#) && !out.contains(r#""stop""#), "{out}");
}

#[test]
fn responses_keeps_max_effort_only_for_models_that_take_it() {
    let effort = |model: &str| {
        let body = json!({"model":model,"messages":[{"role":"user","content":"hi"}],"reasoning_effort":"max"});
        crate::chat_request_to_responses(&body)["reasoning"]["effort"].clone()
    };
    assert_eq!(effort("gpt-6-astra"), "max");
    assert_eq!(effort("gpt-5.6"), "max");
    assert_eq!(effort("gpt-5.5"), "xhigh");
}

#[test]
fn claude_bound_max_tokens_is_held_to_the_model_ceiling() {
    let body = br#"{"messages":[{"role":"user","content":"hi"}],"max_tokens":500000}"#;
    let shaped = crate::claude_messages::ensure_claude_messages_for(body, "claude", "claude-sonnet-5-5");
    assert_eq!(serde_json::from_slice::<Value>(&shaped).unwrap()["max_tokens"], 128_000);
}
