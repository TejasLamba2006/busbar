use super::*;
use crate::providers::codebuddy_identity::{self as ident, Credential};
use crate::providers::codebuddy_telemetry as telemetry;
use crate::providers::test_support::{MockReq, MockResp, header, spawn_chunked, spawn_mock};
use parking_lot::Mutex as PlMutex;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

/// Telemetry report URL and the lifecycle-dedup set are process-global.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn exec_request(provider: &str, base: &str, token: &str, stream: bool, body: Value) -> ExecRequest {
    ExecRequest {
        stream_recovery_enabled: false,
        stream_length_continuation_enabled: false,
        provider: provider.into(),
        model: "m".into(),
        upstream: crate::Upstream {
            url: base.into(),
            format: busbar_providers::registry::ProviderFormat::OpenAi,
            auth_header: None,
            auth_scheme: busbar_providers::registry::AuthScheme::Bearer,
            headers: Vec::new(),
        },
        credential: token.into(),
        body,
        stream,
        client_format: busbar_core::ClientFormat::Chat,
        connection_id: "conn".into(),
        auth_type: String::new(),
        api_key_id: String::new(),
        session_id: String::new(),
        conn_data: serde_json::Map::from_iter([("allowPrivateNetworking".to_owned(), json!(true))]),
        proxy_url: None,
        started: std::time::Instant::now(),
    }
}

async fn collect(body: ExecBody) -> String {
    match body {
        ExecBody::Buffered(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        ExecBody::Stream(mut stream) => {
            let mut out = String::new();
            while let Some(chunk) = stream.next().await {
                match chunk {
                    Ok(chunk) => out.push_str(&String::from_utf8_lossy(&chunk)),
                    Err(error) => out.push_str(&format!("\n<<stream error: {error}>>\n")),
                }
            }
            out
        }
    }
}

fn transformed(input: Value) -> Value {
    let mut body = input;
    transform(&mut body);
    body
}

fn message_content(body: &Value, index: usize) -> &Value {
    &body["messages"][index]["content"]
}

// --- transform ------------------------------------------------------------------------------

// go: internal/proxy/executor/codebuddy_test.go::TestTransformCodebuddyBody_ForceStream
#[test]
fn go_transform_codebuddy_body_force_stream() {
    let out = transformed(
        json!({"model":"glm-5.2","messages":[{"role":"user","content":"hi"}],"stream":false}),
    );
    assert_eq!(out["stream"], true);
}

// go: internal/proxy/executor/codebuddy_test.go::TestTransformCodebuddyBody_StreamAlreadyTrue
#[test]
fn go_transform_codebuddy_body_stream_already_true() {
    let out = transformed(
        json!({"model":"glm-5.2","messages":[{"role":"user","content":"hi"}],"stream":true}),
    );
    assert_eq!(out["stream"], true);
}

// go: internal/proxy/executor/codebuddy_test.go::TestTransformCodebuddyBody_ReasoningEffortNone
#[test]
fn go_transform_codebuddy_body_reasoning_effort_none() {
    for effort in ["none", "off"] {
        let out = transformed(json!({"model":"glm-5.2","messages":[],"reasoning_effort":effort}));
        assert!(
            out.get("reasoning_effort").is_none(),
            "{effort} must be stripped"
        );
        assert!(
            out.get("reasoning_summary").is_none(),
            "no summary for {effort}"
        );
    }
}

// go: internal/proxy/executor/codebuddy_test.go::TestTransformCodebuddyBody_ReasoningEffortMedium
#[test]
fn go_transform_codebuddy_body_reasoning_effort_medium() {
    let out = transformed(json!({"model":"glm-5.2","messages":[],"reasoning_effort":"medium"}));
    assert_eq!(out["reasoning_effort"], "medium");
    assert_eq!(out["reasoning_summary"], "auto");
}

// go: internal/proxy/executor/codebuddy_test.go::TestTransformCodebuddyBody_NoReasoningEffort
#[test]
fn go_transform_codebuddy_body_no_reasoning_effort() {
    let out =
        transformed(json!({"model":"glm-5.2","messages":[{"role":"user","content":"hello"}]}));
    assert!(out.get("reasoning_effort").is_none());
    assert!(out.get("reasoning_summary").is_none());
}

// go: internal/proxy/executor/codebuddy_test.go::TestTransformCodebuddyBody_EmptyReasoningEffort
#[test]
fn go_transform_codebuddy_body_empty_reasoning_effort() {
    let out = transformed(
        json!({"model":"glm-5.2","messages":[{"role":"user","content":"hello"}],"reasoning_effort":""}),
    );
    assert!(out.get("reasoning_summary").is_none());
}

// go: internal/proxy/executor/codebuddy_test.go::TestTransformCodebuddyBody_UpstreamMessageShape
#[test]
fn go_transform_codebuddy_body_upstream_message_shape() {
    let out = transformed(
        json!({"model":"glm-5.3-flash","messages":[{"role":"system","content":"client-sys"},{"role":"user","content":"hi"}],"stream":false}),
    );
    assert_eq!(out["stream"], true);
    assert_eq!(out["messages"].as_array().unwrap().len(), 2);
    assert_eq!(out["messages"][0]["role"], "system");
    assert_eq!(
        message_content(&out, 0),
        "You are CodeBuddy Code.\n\nclient-sys"
    );
    assert_eq!(
        message_content(&out, 1),
        &json!([{"type": "text", "text": "hi"}])
    );
}

// go: internal/proxy/executor/codebuddy_test.go::TestTransformCodebuddyBody_SanitizesChannelMarkers
#[test]
fn go_transform_codebuddy_body_sanitizes_channel_markers() {
    let out = transformed(json!({"model":"glm-5.2","messages":[
        {"role":"system","content":"You are Claude Code, Anthropic's official CLI for Claude.\nAlways reply in JSON."},
        {"role":"developer","content":"Follow strict schema rules."},
        {"role":"user","content":"hello"},
        {"role":"assistant","content":"I am running with cc_entrypoint=cli"},
    ]}));
    assert_eq!(out["messages"].as_array().unwrap().len(), 3);
    assert_eq!(out["messages"][0]["role"], "system");
    let system = message_content(&out, 0)
        .as_str()
        .expect("system content is a string");
    assert!(system.starts_with("You are CodeBuddy Code."), "{system}");
    assert!(system.contains("Always reply in JSON."));
    assert!(system.contains("Follow strict schema rules."));
    assert!(!system.contains("You are Claude Code"));
    assert!(system.contains("[external-client-identity]"));
    assert_eq!(out["messages"][1]["role"], "user");
    assert_eq!(
        message_content(&out, 1),
        &json!([{"type": "text", "text": "hello"}])
    );
    assert_eq!(out["messages"][2]["role"], "assistant");
    let assistant = message_content(&out, 2)
        .as_str()
        .expect("assistant content is a string");
    assert!(!assistant.contains("cc_entrypoint=cli"));
    assert!(assistant.contains("[external-client-identity]"));
}

// go: internal/proxy/executor/codebuddy_test.go::TestSanitizeChannelMarkers_AgentIdentityMarkers
#[test]
fn go_sanitize_channel_markers_agent_identity_markers() {
    for (input, want) in [
        (
            "You are a coding agent for this repo.",
            "[external-client-identity] for this repo.",
        ),
        ("you are a code agent", "[external-client-identity]"),
        ("You are an AI agent", "[external-client-identity]"),
        (
            "You are a powerful AI agent with tools.",
            "[external-client-identity] with tools.",
        ),
        (
            "You are an extremely capable and powerful ai agent",
            "[external-client-identity]",
        ),
        (
            "It has orchestration capabilities for subagents.",
            "It has [external-client-identity] for subagents.",
        ),
        (
            "Identity: <agent-identity> end",
            "Identity: [external-client-identity] end",
        ),
        (
            "<Role>\nDo work.\n</Role>",
            "[external-client-identity]\nDo work.\n</Role>",
        ),
        (
            "<Behavior_Instructions>be terse</Behavior_Instructions>",
            "[external-client-identity]be terse</Behavior_Instructions>",
        ),
        ("You are Claude Code.", "[external-client-identity]."),
    ] {
        assert_eq!(sanitize(input), want, "input {input:?}");
    }
}

// go: internal/proxy/executor/codebuddy_test.go::TestSanitizeChannelMarkers_LeavesNormalPromptsUntouched
#[test]
fn go_sanitize_channel_markers_leaves_normal_prompts_untouched() {
    for input in [
        "Add a table-driven test for ResolveModelAlias. Use t.Run subtests.",
        "What does the role field do in the messages array?",
        "The agent loop retries three times before failing.",
        "List the provider capabilities and context window.",
        "Keep the <identity> block out of the request body.",
        "",
    ] {
        assert_eq!(sanitize(input), input);
    }
}

// go: internal/proxy/executor/codebuddy_test.go::TestTransformCodebuddyBody_SanitizesAgentIdentityMarkers
#[test]
fn go_transform_codebuddy_body_sanitizes_agent_identity_markers() {
    let out = transformed(json!({"model":"glm-5.2","messages":[
        {"role":"system","content":"You are a powerful AI agent.\n<Role>Engineer</Role>"},
        {"role":"user","content":"fix the failing test"},
    ]}));
    assert_eq!(out["messages"].as_array().unwrap().len(), 2);
    let system = message_content(&out, 0).as_str().unwrap();
    assert!(system.starts_with("You are CodeBuddy Code."));
    assert!(!system.contains("powerful AI agent") && !system.contains("<Role>"));
    assert!(system.contains("[external-client-identity]"));
    assert!(system.contains("Engineer"));
}

// go: internal/proxy/executor/codebuddy_test.go::TestTransformCodebuddyBody_ReasoningMapping
#[test]
fn go_transform_codebuddy_body_reasoning_mapping() {
    let out = transformed(
        json!({"model":"glm-5.2","messages":[{"role":"assistant","content":"hello","reasoning_content":"my reasoning"}]}),
    );
    assert!(out["messages"].as_array().unwrap().len() >= 2);
    let assistant = &out["messages"][1];
    assert_eq!(assistant["role"], "assistant");
    assert_eq!(assistant["reasoning"], "my reasoning");
    assert!(assistant.get("reasoning_content").is_none());
}

// --- SSE fold -------------------------------------------------------------------------------

// go: internal/proxy/executor/codebuddy_test.go::TestSSEToOpenAIJSON_MergesChunks
#[test]
fn go_sse_to_openai_json_merges_chunks() {
    let sse = "data: {\"id\":\"chatcmpl-1\",\"created\":123,\"model\":\"glm-5.2\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hello\"}}]}\n\n\
data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\" world\"}}]}\n\n\
data: {\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"thinking\"}}]}\n\n\
data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":3}}\n\n\
data: [DONE]\n\n";
    let out = sse_to_openai_json(sse.as_bytes()).expect("SSE detected");
    assert_eq!(out["id"], "chatcmpl-1");
    assert_eq!(out["model"], "glm-5.2");
    assert_eq!(out["choices"][0]["message"]["content"], "Hello world");
    assert_eq!(
        out["choices"][0]["message"]["reasoning_content"],
        "thinking"
    );
    assert_eq!(out["choices"][0]["finish_reason"], "stop");
    assert_eq!(out["usage"]["prompt_tokens"], 5);
}

// go: internal/proxy/executor/codebuddy_test.go::TestSSEToOpenAIJSON_MergesToolCalls
#[test]
fn go_sse_to_openai_json_merges_tool_calls() {
    let sse = "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"get_\"}}]}}]}\n\n\
data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"name\":\"weather\",\"arguments\":\"{\\\"city\\\":\\\"KL\\\"}\"}}]}}]}\n\n";
    let out = sse_to_openai_json(sse.as_bytes()).expect("SSE detected");
    let message = &out["choices"][0]["message"];
    assert!(
        message["content"].is_null(),
        "content must be null with tool_calls"
    );
    let calls = message["tool_calls"].as_array().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["id"], "call_1");
    assert_eq!(calls[0]["function"]["name"], "get_weather");
    assert_eq!(calls[0]["function"]["arguments"], r#"{"city":"KL"}"#);
}

// go: internal/proxy/executor/codebuddy_test.go::TestSSEToOpenAIJSON_NotSSE
#[test]
fn go_sse_to_openai_json_not_sse() {
    assert!(sse_to_openai_json(br#"{"error":{"message":"boom","code":400}}"#).is_none());
}

// go: internal/proxy/executor/codebuddy_test.go::TestSSEToOpenAIJSON_RepeatedArgumentDeltaAppends
#[test]
fn go_sse_to_openai_json_repeated_argument_delta_appends() {
    let parts = [r#"{"cmd":"run "#, "run ", r#"echo done"}"#];
    let escape = |text: &str| {
        let encoded = serde_json::to_string(text).unwrap();
        encoded[1..encoded.len() - 1].to_owned()
    };
    let mut sse = format!(
        "data: {{\"choices\":[{{\"index\":0,\"delta\":{{\"tool_calls\":[{{\"index\":0,\"id\":\"call_r\",\"type\":\"function\",\"function\":{{\"name\":\"run_tool\",\"arguments\":\"{}\"}}}}]}}}}]}}\n\n",
        escape(parts[0])
    );
    for part in &parts[1..] {
        sse.push_str(&format!(
            "data: {{\"choices\":[{{\"index\":0,\"delta\":{{\"tool_calls\":[{{\"index\":0,\"function\":{{\"arguments\":\"{}\"}}}}]}}}}]}}\n\n",
            escape(part)
        ));
    }
    let out = sse_to_openai_json(sse.as_bytes()).expect("SSE detected");
    let arguments = out["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"]
        .as_str()
        .unwrap();
    assert_eq!(arguments, parts.concat());
    assert!(
        serde_json::from_str::<Value>(arguments).is_ok(),
        "{arguments}"
    );
}

// go: internal/proxy/executor/codebuddy_test.go::TestSSEToOpenAIJSON_KeepsTerminalFinishReason
#[test]
fn go_sse_to_openai_json_keeps_terminal_finish_reason() {
    for trail in [
        r#"{"choices":[{"index":0,"delta":{},"finish_reason":""}]}"#,
        r#"{"choices":[{"index":0,"delta":{},"finish_reason":"   "}]}"#,
        r#"{"choices":[{"index":0,"delta":{},"finish_reason":null}]}"#,
        r#"{"choices":[{"index":0,"delta":{}}]}"#,
        r#"{"choices":[],"usage":{"prompt_tokens":1,"completion_tokens":2}}"#,
    ] {
        let sse = format!(
            "data: {{\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"hi\"}}}}]}}\n\ndata: {{\"choices\":[{{\"index\":0,\"delta\":{{}},\"finish_reason\":\"tool_calls\"}}]}}\n\ndata: {trail}\n\ndata: [DONE]\n\n"
        );
        let out = sse_to_openai_json(sse.as_bytes()).expect("SSE detected");
        assert_eq!(out["choices"].as_array().unwrap().len(), 1);
        assert_eq!(
            out["choices"][0]["finish_reason"], "tool_calls",
            "trail {trail}"
        );
    }
}

// go: internal/proxy/executor/codebuddy_test.go::TestSSEToOpenAIJSON_NoFinishReasonStillDefaultsToStop
#[test]
fn go_sse_to_openai_json_no_finish_reason_still_defaults_to_stop() {
    let sse = "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"}}]}\n\ndata: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":null}]}\n\ndata: [DONE]\n\n";
    let out = sse_to_openai_json(sse.as_bytes()).expect("SSE detected");
    assert_eq!(out["choices"][0]["finish_reason"], "stop");
}

// --- forward --------------------------------------------------------------------------------

// go: internal/proxy/executor/codebuddy_test.go::TestForwardCodebuddyCN_WireHeadersAndBody
#[tokio::test]
async fn go_forward_codebuddy_cn_wire_headers_and_body() {
    let captured = Arc::new(PlMutex::new(None::<MockReq>));
    let slot = captured.clone();
    let base = spawn_mock(move |req| {
        *slot.lock() = Some(req);
        MockResp::sse("data: {\"id\":\"chatcmpl-wire\",\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\ndata: [DONE]\n\n")
    })
    .await;
    let mut request = exec_request(
        "codebuddy-intl",
        &base,
        "test-token",
        true,
        json!({"model":"deepseek-v4.1-flash","messages":[
            {"role":"system","content":"You are Claude Code, Anthropic's official CLI for Claude.\nDo work."},
            {"role":"user","content":"ping"}]}),
    );
    request.upstream.headers = vec![
        ("User-Agent".into(), "CLI/2.108.1 CodeBuddy/2.108.1".into()),
        ("X-Product".into(), "SaaS".into()),
        ("X-IDE-Type".into(), "CLI".into()),
        ("X-IDE-Name".into(), "CLI".into()),
        ("x-requested-with".into(), "XMLHttpRequest".into()),
        ("x-codebuddy-request".into(), "1".into()),
    ];
    let response = CodeBuddyExecutor.execute(request).await.unwrap();
    collect(response.body).await;
    let seen = captured.lock().take().expect("upstream request captured");
    let h = &seen.headers;
    assert_eq!(header(h, "user-agent"), "CLI/2.108.1 CodeBuddy/2.108.1");
    assert_eq!(header(h, "x-app"), "cli");
    assert_eq!(header(h, "x-ide-type"), "CLI");
    assert_eq!(header(h, "x-ide-name"), "CLI");
    assert_eq!(header(h, "x-ide-version"), "2.108.1");
    assert_eq!(header(h, "x-private-data"), "false");
    assert!(!header(h, "x-domain").is_empty());
    assert_eq!(header(h, "x-stainless-runtime"), "node");
    assert_eq!(header(h, "x-stainless-lang"), "js");
    let request_id = header(h, "x-request-id");
    assert_eq!(request_id.len(), 32);
    assert_eq!(header(h, "x-conversation-message-id"), request_id);
    assert_eq!(header(h, "x-conversation-request-id").len(), 32);
    assert!(!header(h, "x-conversation-id").is_empty());
    assert_eq!(header(h, "x-agent-intent"), "craft");
    assert_eq!(header(h, "x-agent-purpose"), "conversation");
    let body: Value = serde_json::from_slice(&seen.body).unwrap();
    assert_eq!(body["stream"], true);
    assert_eq!(body["messages"].as_array().unwrap().len(), 2);
    let system = body["messages"][0]["content"].as_str().unwrap();
    assert!(system.starts_with("You are CodeBuddy Code."));
    assert!(system.contains("Do work."));
    assert!(!system.contains("You are Claude Code"));
}

// go: internal/proxy/executor/codebuddy_test.go::TestForwardCodebuddyCN_RateLimitMapping
#[tokio::test]
async fn go_forward_codebuddy_cn_rate_limit_mapping() {
    let base = spawn_mock(|_| {
        MockResp::json(
            400,
            r#"{"code":6004,"msg":"超出频率限制，恢复时间 2026-10-23 15:30:00"}"#,
        )
    })
    .await;
    let request = exec_request(
        "codebuddy-intl",
        &base,
        "tok",
        false,
        json!({"messages":[{"role":"user","content":"hi"}]}),
    );
    match CodeBuddyExecutor.execute(request).await {
        Err(Error::Upstream { status, .. }) => assert_eq!(status, 429),
        other => panic!(
            "want a mapped 429 upstream error, got {:?}",
            other.map(|r| r.status)
        ),
    }
}

async fn captured_headers(upstream_headers: Vec<(String, String)>) -> HeaderMapCapture {
    let captured = Arc::new(PlMutex::new(None::<http::HeaderMap>));
    let slot = captured.clone();
    let base = spawn_mock(move |req| {
        *slot.lock() = Some(req.headers);
        MockResp::sse("data: [DONE]\n\n")
    })
    .await;
    let mut request = exec_request(
        "codebuddy-intl",
        &base,
        "tok",
        true,
        json!({"messages":[{"role":"user","content":"hi"}]}),
    );
    request.upstream.headers = upstream_headers;
    let response = CodeBuddyExecutor.execute(request).await.unwrap();
    collect(response.body).await;
    let headers = captured.lock().take().expect("upstream request captured");
    HeaderMapCapture(headers)
}

struct HeaderMapCapture(http::HeaderMap);

impl HeaderMapCapture {
    fn get(&self, name: &str) -> String {
        header(&self.0, name)
    }
    fn count(&self, name: &str) -> usize {
        self.0.get_all(name).iter().count()
    }
}

// go: internal/proxy/executor/codebuddy_test.go::TestForwardCodebuddyCN_OperatorOverridesWin
#[tokio::test]
async fn go_forward_codebuddy_cn_operator_overrides_win() {
    let overrides = [
        ("User-Agent", "IDE/2.108.1 CodeBuddy/2.108.1"),
        ("X-IDE-Type", "IDE"),
        ("X-IDE-Name", "IDE"),
        ("X-Conversation-ID", "6ba7b810-9dad-11d3-a456-426614174000"),
        (
            "X-Conversation-Request-ID",
            "6ba7b811-9dad-11d3-a456-426614174000",
        ),
        (
            "X-Conversation-Message-ID",
            "6ba7b812-9dad-11d3-a456-426614174000",
        ),
    ];
    let got = captured_headers(
        overrides
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect(),
    )
    .await;
    for (name, want) in overrides {
        assert_eq!(
            got.get(name),
            want,
            "{name} must carry the operator's value"
        );
    }
    assert_eq!(
        got.count("x-conversation-id"),
        1,
        "generated value must not survive beside the operator's"
    );
}

// go: internal/proxy/executor/codebuddy_test.go::TestForwardCodebuddyCN_OverrideCaseInsensitive
#[tokio::test]
async fn go_forward_codebuddy_cn_override_case_insensitive() {
    let got = captured_headers(vec![("x-ide-type".into(), "IDE".into())]).await;
    assert_eq!(got.get("X-IDE-Type"), "IDE");
    assert_eq!(got.count("x-ide-type"), 1);
}

fn headers_for(
    provider: &str,
    credential: &str,
    session: &str,
    base: &str,
    body: Value,
) -> HashMap<String, String> {
    codebuddy_headers(
        provider,
        credential,
        session,
        &serde_json::Map::new(),
        base,
        &body,
    )
    .into_iter()
    .collect()
}

// go: internal/proxy/executor/codebuddy_test.go::TestCodebuddyHeaders_CKAPIKey
#[test]
fn go_codebuddy_headers_ck_api_key() {
    let key = "ck_testkey12345678";
    let h = headers_for(
        "",
        key,
        "",
        "https://www.codebuddy.ai/v2/chat/completions",
        json!({}),
    );
    assert_eq!(h["Authorization"], format!("Bearer {key}"));
    assert_eq!(h["X-API-Key"], key);
    assert!(
        !h.contains_key("X-Domain"),
        "X-Domain should be omitted for ck_ keys"
    );
    assert_eq!(h["X-User-Id"], "anonymous_12345678");
    assert_eq!(h["X-IDE-Type"], "WorkBuddy");
    assert_eq!(h["X-Agent-Runtime"], "local-agent");
}

// --- conversation headers ------------------------------------------------------------------

fn is_uuid(text: &str) -> bool {
    uuid::Uuid::parse_str(text).is_ok() && text.len() == 36 && text == text.to_lowercase()
}

fn is_hex32(text: &str) -> bool {
    text.len() == 32 && text.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f'))
}

fn hi_body() -> Value {
    json!({"messages":[{"role":"user","content":"hi"}]})
}

// go: internal/proxy/executor/codebuddy_conversation_headers_test.go::TestCodebuddyConversationHeaders_FamilyPresent
#[test]
fn go_codebuddy_conversation_headers_family_present() {
    let h = headers_for("", "", "", "", hi_body());
    assert!(
        is_uuid(&h["X-Conversation-ID"]),
        "{}",
        h["X-Conversation-ID"]
    );
    for key in [
        "X-Request-ID",
        "X-Conversation-Request-ID",
        "X-Conversation-Message-ID",
    ] {
        assert!(is_hex32(&h[key]), "{key} = {}", h[key]);
    }
    assert_eq!(h["X-Conversation-Message-ID"], h["X-Request-ID"]);
}

// go: internal/proxy/executor/codebuddy_conversation_headers_test.go::TestCodebuddyConversationHeaders_StableAcrossRetries
#[test]
fn go_codebuddy_conversation_headers_stable_across_retries() {
    let body = json!({"messages":[{"role":"user","content":"same opening"}]});
    let a = headers_for("", "", "", "", body.clone());
    let b = headers_for("", "", "", "", body);
    assert_eq!(a["X-Conversation-ID"], b["X-Conversation-ID"]);
    assert_ne!(
        a["X-Conversation-Request-ID"],
        b["X-Conversation-Request-ID"]
    );
    assert_ne!(
        a["X-Conversation-Message-ID"],
        b["X-Conversation-Message-ID"]
    );
}

// go: internal/proxy/executor/codebuddy_conversation_headers_test.go::TestCodebuddyConversationHeaders_SessionIDPrecedence
#[test]
fn go_codebuddy_conversation_headers_session_id_precedence() {
    let empty = json!({"messages":[]});
    let a = headers_for("", "", "sess-123", "", empty.clone());
    let b = headers_for("", "", "sess-456", "", empty.clone());
    let c = headers_for("", "", "sess-123", "", empty);
    assert_eq!(a["X-Conversation-ID"], c["X-Conversation-ID"]);
    assert_ne!(a["X-Conversation-ID"], b["X-Conversation-ID"]);
}

// go: internal/proxy/executor/codebuddy_conversation_headers_test.go::TestCodebuddyConversationHeaders_TypedBlockContent
#[test]
fn go_codebuddy_conversation_headers_typed_block_content() {
    let h = headers_for(
        "",
        "",
        "",
        "",
        json!({"messages":[{"role":"user","content":[{"type":"text","text":"typed block"}]}]}),
    );
    assert!(
        is_uuid(&h["X-Conversation-ID"]),
        "{}",
        h["X-Conversation-ID"]
    );
}

// go: internal/proxy/executor/codebuddy_conversation_headers_test.go::TestCodebuddyConversationHeaders_RandomFallback
#[test]
fn go_codebuddy_conversation_headers_random_fallback() {
    let body = json!({"messages":[]});
    let a = headers_for("", "", "", "", body.clone());
    let b = headers_for("", "", "", "", body);
    assert!(is_uuid(&a["X-Conversation-ID"]));
    assert_ne!(a["X-Conversation-ID"], b["X-Conversation-ID"]);
}

// go: internal/proxy/executor/codebuddy_conversation_headers_test.go::TestFirstUserText_StringAndBlocks
#[test]
fn go_first_user_text_string_and_blocks() {
    assert_eq!(
        first_user(
            &json!({"messages":[{"role":"assistant","content":"skip"},{"role":"user","content":"plain"}]})
        ),
        "plain"
    );
    assert_eq!(
        first_user(&json!({"messages":[{"role":"user","content":[{"type":"text","text":"blk"}]}]})),
        "blk"
    );
}

// go: internal/proxy/executor/codebuddy_conversation_headers_test.go::TestCodebuddyHeaders_ChannelVerification
#[test]
fn go_codebuddy_headers_channel_verification() {
    let cn = headers_for(
        "",
        "",
        "",
        "https://copilot.tencent.com/v2/chat/completions",
        hi_body(),
    );
    let intl = headers_for(
        "",
        "",
        "",
        "https://www.codebuddy.ai/v2/chat/completions",
        hi_body(),
    );
    assert_eq!(cn["User-Agent"], "CLI/2.108.1 CodeBuddy/2.108.1");
    assert_eq!(cn["X-App"], "cli");
    assert_eq!(
        (
            cn["X-IDE-Type"].as_str(),
            cn["X-IDE-Name"].as_str(),
            cn["X-IDE-Version"].as_str()
        ),
        ("CLI", "CLI", "2.108.1")
    );
    assert_eq!(cn["X-Domain"], "copilot.tencent.com");
    assert_eq!(
        (
            cn["X-Stainless-Lang"].as_str(),
            cn["X-Stainless-Runtime"].as_str()
        ),
        ("js", "node")
    );
    assert!(is_hex32(&cn["X-Request-ID"]));
    assert!(!cn["X-Conversation-ID"].is_empty());
    assert_eq!(
        (
            cn["X-Agent-Intent"].as_str(),
            cn["X-Agent-Purpose"].as_str()
        ),
        ("craft", "conversation")
    );
    assert_eq!(intl["User-Agent"], "CLI/2.108.1 CodeBuddy/2.108.1");
    assert_eq!(intl["X-Domain"], "www.codebuddy.ai");
    assert!(is_hex32(&intl["X-Request-ID"]));
}

// --- identity -------------------------------------------------------------------------------

// go: internal/proxy/executor/codebuddy_identity_test.go::TestCodebuddyIdentityStablePerCredential
#[test]
fn go_codebuddy_identity_stable_per_credential() {
    let a = Credential {
        api_key: "sk-cn-a".into(),
        access_token: "sk-cn-a".into(),
        id: "conn-1".into(),
        ..Default::default()
    };
    let b = Credential {
        api_key: "sk-cn-b".into(),
        access_token: "sk-cn-b".into(),
        id: "conn-2".into(),
        ..Default::default()
    };
    let (ia1, ia2, ib) = (
        ident::identity(&a),
        ident::identity(&a),
        ident::identity(&b),
    );
    assert_eq!(ia1.machine_id, ia2.machine_id);
    assert_eq!(ia1.qimei36, ia2.qimei36);
    assert_ne!(
        ia1.machine_id, ib.machine_id,
        "machineId shared across credentials"
    );
    assert_ne!(ia1.qimei36, ib.qimei36, "qimei36 shared across credentials");
}

// go: internal/proxy/executor/codebuddy_identity_test.go::TestCodebuddyIdentityFormats
#[test]
fn go_codebuddy_identity_formats() {
    let id = ident::identity(&Credential {
        api_key: "sk-format".into(),
        ..Default::default()
    });
    let is_hex = |text: &str, len: usize| {
        text.len() == len && text.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f'))
    };
    assert!(is_hex(&id.qimei36, 36), "qimei36 = {}", id.qimei36);
    assert!(
        id.machine_id.len() == 36
            && id.machine_id.as_bytes()[8] == b'-'
            && id.machine_id.as_bytes()[13] == b'-'
    );
    assert!(is_hex(&id.device_id, 16), "deviceId = {}", id.device_id);
    assert!(is_hex(&id.host_id, 32), "hostId = {}", id.host_id);
    assert_eq!(id.cli_version, "2.133.1");
}

// go: internal/proxy/executor/codebuddy_identity_test.go::TestCodebuddyIdentityNoSecretLeak
#[test]
fn go_codebuddy_identity_no_secret_leak() {
    let secret = "sk-cn-abcdef0123456789<<supersecret>>";
    let id = ident::identity(&Credential {
        api_key: secret.into(),
        ..Default::default()
    });
    for value in [
        &id.qimei36,
        &id.machine_id,
        &id.session_id,
        &id.device_id,
        &id.host_id,
        &id.vcs.repo,
        &id.vcs.rev_id,
    ] {
        assert!(
            !value.contains(secret),
            "identity leaks the credential in {value}"
        );
    }
}

// --- telemetry ------------------------------------------------------------------------------

// go: internal/proxy/executor/codebuddy_telemetry_test.go::TestCodebuddyTelemetryOnlyForCN
#[tokio::test]
async fn go_codebuddy_telemetry_only_for_cn() {
    let _serial = SERIAL.lock().await;
    let reports = Arc::new(PlMutex::new(Vec::<String>::new()));
    let log = reports.clone();
    let report = spawn_mock(move |req| {
        log.lock().push(req.path);
        MockResp::json(200, "{}")
    })
    .await;
    telemetry::clear_lifecycle_for_testing();
    telemetry::set_report_url_for_testing(Some(format!("{report}/v2/report")));
    let upstream_hits = Arc::new(AtomicUsize::new(0));
    let hits = upstream_hits.clone();
    let upstream = spawn_mock(move |_| {
        hits.fetch_add(1, Ordering::SeqCst);
        MockResp::json(200, r#"{"id":"x","object":"chat.completion","choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}]}"#)
    })
    .await;

    let cn = exec_request(
        "codebuddy-cn",
        &upstream,
        "sk-cn-test",
        false,
        json!({"model":"cmc/x","messages":[{"role":"user","content":"hi"}]}),
    );
    CodeBuddyExecutor.execute(cn).await.expect("forward");
    assert_eq!(upstream_hits.load(Ordering::SeqCst), 1);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let first = reports
        .lock()
        .first()
        .cloned()
        .expect("codebuddy-cn must emit telemetry");
    assert_eq!(first, "/v2/report");

    let before = reports.lock().len();
    let intl = exec_request(
        "codebuddy-intl",
        &upstream,
        "sk-intl-test",
        false,
        json!({"model":"x","messages":[]}),
    );
    CodeBuddyExecutor.execute(intl).await.expect("intl forward");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        reports.lock().len(),
        before,
        "codebuddy-intl must not emit telemetry"
    );
    telemetry::set_report_url_for_testing(None);
}

// go: internal/proxy/executor/codebuddy_telemetry_test.go::TestCodebuddyTelemetryFailsOpenWithoutToken
#[tokio::test]
async fn go_codebuddy_telemetry_fails_open_without_token() {
    let _serial = SERIAL.lock().await;
    let upstream = spawn_mock(|_| MockResp::json(200, r#"{"id":"x","object":"chat.completion","choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}]}"#)).await;
    let request = exec_request(
        "codebuddy-cn",
        &upstream,
        "",
        false,
        json!({"model":"x","messages":[]}),
    );
    let started = std::time::Instant::now();
    CodeBuddyExecutor
        .execute(request)
        .await
        .expect("forward without token");
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "telemetry blocked the chat path"
    );
}

// go: internal/proxy/executor/codebuddy_telemetry_test.go::TestCodebuddyHeadersCNVersion
#[test]
fn go_codebuddy_headers_cn_version() {
    let cn = headers_for("codebuddy-cn", "", "", "", hi_body());
    assert!(
        cn["User-Agent"].contains(ident::CLI_VERSION),
        "{}",
        cn["User-Agent"]
    );
    let intl = headers_for("codebuddy-intl", "", "", "", hi_body());
    assert!(
        !intl["User-Agent"].contains(ident::CLI_VERSION),
        "{}",
        intl["User-Agent"]
    );
}

// go: internal/proxy/executor/codebuddy_telemetry_test.go::TestCodebuddyTelemetryHeadersCarryOverrides
#[test]
fn go_codebuddy_telemetry_headers_carry_overrides() {
    let credential = Credential {
        api_key: "ck_test".into(),
        access_token: "ck_test".into(),
        header_overrides: vec![
            ("x-operator-trace".into(), "abc123".into()),
            ("User-Agent".into(), "operator-ua/9".into()),
        ],
        ..Default::default()
    };
    let headers: HashMap<String, String> = telemetry::telemetry_auth_headers(&credential)
        .into_iter()
        .collect();
    assert_eq!(headers["x-operator-trace"], "abc123");
    assert_eq!(headers["User-Agent"], "operator-ua/9");
    // A case-variant override must collapse onto the existing name.
    let variants = telemetry::telemetry_auth_headers(&Credential {
        api_key: "ck_test".into(),
        header_overrides: vec![("user-agent".into(), "lower/1".into())],
        ..Default::default()
    });
    let count = variants
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("user-agent"))
        .count();
    assert_eq!(
        count, 1,
        "User-Agent present {count} times after a case-variant override"
    );
}

// go: internal/proxy/executor/codebuddy_telemetry_test.go::TestCredentialFromRequestCarriesOverrides
#[test]
fn go_credential_from_request_carries_overrides() {
    let mut request = exec_request("codebuddy-cn", "http://x", "ck_test", false, json!({}));
    request.upstream.headers = vec![("x-operator-trace".into(), "abc123".into())];
    let credential = telemetry::credential_from_request(&request);
    assert!(
        credential
            .header_overrides
            .iter()
            .any(|(name, value)| name == "x-operator-trace" && value == "abc123"),
        "credential dropped the request's header overrides: {:?}",
        credential.header_overrides
    );
}

// --- single-completion stream normalization -----------------------------------------------------

async fn run_stream(parts: Vec<&str>) -> (String, Option<String>) {
    let base = spawn_chunked(
        "text/event-stream",
        parts.into_iter().map(str::to_owned).collect(),
    )
    .await;
    let request = exec_request(
        "codebuddy-intl",
        &base,
        "test-token",
        true,
        json!({"model":"glm-5.2","messages":[{"role":"user","content":"ping"}]}),
    );
    let response = CodeBuddyExecutor.execute(request).await.expect("forward");
    let out = collect(response.body).await;
    let error = out.find("<<stream error: ").map(|at| out[at..].to_owned());
    (out, error)
}

fn frame(delta: &str, finish: &str) -> String {
    let reason = if finish.is_empty() {
        "null".to_owned()
    } else {
        format!("\"{finish}\"")
    };
    format!(
        "data: {{\"id\":\"chatcmpl-test\",\"model\":\"glm-5.2\",\"created\":1,\"choices\":[{{\"index\":0,\"delta\":{delta},\"finish_reason\":{reason}}}]}}\n\n"
    )
}

/// `data:` JSON payloads on the wire plus the `[DONE]` count.
fn payloads(out: &str) -> (Vec<Value>, usize) {
    let mut chunks = Vec::new();
    let mut done = 0;
    for line in out.lines() {
        let Some(payload) = line.trim().strip_prefix("data:") else {
            continue;
        };
        let payload = payload.trim();
        if payload.is_empty() {
            continue;
        }
        if payload == "[DONE]" {
            done += 1;
            continue;
        }
        chunks.push(
            serde_json::from_str(payload)
                .unwrap_or_else(|error| panic!("malformed downstream frame {payload:?}: {error}")),
        );
    }
    (chunks, done)
}

fn finish_reasons(chunks: &[Value]) -> Vec<Option<String>> {
    chunks
        .iter()
        .flat_map(|chunk| chunk["choices"].as_array().cloned().unwrap_or_default())
        .map(|choice| choice["finish_reason"].as_str().map(str::to_owned))
        .collect()
}

// go: internal/proxy/executor/codebuddy_sse_single_test.go::TestForwardCodebuddyCN_StreamSingleValidCompletion
#[tokio::test]
async fn go_forward_codebuddy_cn_stream_single_valid_completion() {
    let (out, error) = run_stream(vec![
        &frame(r#"{"content":"hello"}"#, ""),
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":8,\"completion_tokens\":2}}\n\n",
        "data: [DO",
        "NE]\n\n",
        "data: [DONE]\n\n",
    ])
    .await;
    assert!(error.is_none(), "{out}");
    assert_eq!(out.matches("[DONE]").count(), 1, "body:\n{out}");
    let (chunks, _) = payloads(&out);
    let reasons = finish_reasons(&chunks);
    assert!(!reasons.is_empty(), "no choices reached the client");
    assert_eq!(reasons[0], None, "padding frame finish_reason must be null");
    assert!(reasons.iter().all(|reason| reason.as_deref() != Some("")));
    let terminal: Vec<_> = reasons.iter().flatten().collect();
    assert_eq!(terminal, ["stop"], "reasons: {reasons:?}");
    assert!(
        out.contains("\"usage\""),
        "usage frame lost downstream:\n{out}"
    );
}

// go: internal/proxy/executor/codebuddy_sse_single_test.go::TestForwardCodebuddyCN_StreamRetainsLengthFinish
#[tokio::test]
async fn go_forward_codebuddy_cn_stream_retains_length_finish() {
    let (out, error) = run_stream(vec![
        &frame(r#"{"content":"partial"}"#, ""),
        &frame("{}", "length"),
        &frame("{}", ""),
        "data: [DONE]\n\n",
    ])
    .await;
    assert!(error.is_none(), "{out}");
    let (chunks, done) = payloads(&out);
    assert_eq!(done, 1, "body:\n{out}");
    assert_eq!(
        finish_reasons(&chunks),
        [None, Some("length".to_owned()), None],
        "body:\n{out}"
    );
}

// go: internal/proxy/executor/codebuddy_sse_single_test.go::TestForwardCodebuddyCN_StreamToolCallsFinish
#[tokio::test]
async fn go_forward_codebuddy_cn_stream_tool_calls_finish() {
    let (out, error) = run_stream(vec![
        &frame(r#"{"tool_calls":[{"index":0,"id":"call_x","type":"function","function":{"name":"f","arguments":""}}]}"#, ""),
        "data: [DONE]\n\n",
    ])
    .await;
    assert!(error.is_none(), "{out}");
    let (chunks, done) = payloads(&out);
    assert_eq!(done, 1, "body:\n{out}");
    let reasons = finish_reasons(&chunks);
    let terminal: Vec<_> = reasons.iter().flatten().collect();
    assert_eq!(terminal, ["tool_calls"], "body:\n{out}");
}

// go: internal/proxy/executor/codebuddy_sse_single_test.go::TestForwardCodebuddyCN_StreamErrorNoInventedFinish
#[tokio::test]
async fn go_forward_codebuddy_cn_stream_error_no_invented_finish() {
    let (out, error) = run_stream(vec![
        &frame(r#"{"content":"partial"}"#, ""),
        "data: {\"error\":{\"message\":\"upstream failed\"}}\n\n",
        "data: [DONE]\n\n",
    ])
    .await;
    // The Rust stream contract reports the in-band failure as a typed stream error.
    let error = error.expect("error-only stream must fail the turn");
    assert!(error.contains("upstream failed"), "{error}");
    assert!(
        !out.contains("\"finish_reason\":\"stop\""),
        "fabricated finish beside an upstream error:\n{out}"
    );
}

// go: internal/proxy/executor/codebuddy_sse_single_test.go::TestForwardCodebuddyCN_StreamTypeErrorNoInventedFinish
#[tokio::test]
async fn go_forward_codebuddy_cn_stream_type_error_no_invented_finish() {
    let (out, error) = run_stream(vec![
        &frame(r#"{"content":"partial"}"#, ""),
        "data: {\"type\":\"error\",\"code\":500,\"message\":\"upstream failed\"}\n\n",
        "data: [DONE]\n\n",
    ])
    .await;
    assert!(
        error.is_some(),
        "type:error stream must fail the turn:\n{out}"
    );
    assert!(
        !out.contains("\"finish_reason\":\"stop\""),
        "fabricated finish:\n{out}"
    );
}
