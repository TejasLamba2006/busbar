//! Account-walk behaviour driven through the HTTP route: provider rewrites, pinned rotation,
//! failover and usage rows.

use std::time::Duration;

use serde_json::{Value, json};

use crate::common::{Reply, call, chat, fixture, spawn_mock};
use crate::support::post;

const OK_BODY: &str = r#"{"id":"chatcmpl-1","object":"chat.completion","created":0,"model":"deepseek-flash","choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}]}"#;

fn read_tool(name: &str) -> Value {
    json!({"type":"function","function":{"name":name,"description":"r","parameters":{"type":"object","properties":{}}}})
}

fn tool_turns() -> Vec<Value> {
    vec![
        json!({"role":"user","content":"hi"}),
        json!({"role":"assistant","content":"","tool_calls":[{"id":"call_1","type":"function","function":{"name":"read","arguments":"{}"}}]}),
        json!({"role":"tool","tool_call_id":"call_1","content":"file contents"}),
    ]
}

// go: internal/handlers/chat/deepseek_reasoning_inject_test.go::TestHandleAccountFallback_DeepSeekInjectsReasoningContent
#[tokio::test]
async fn deepseek_injects_reasoning_content() {
    let upstream = spawn_mock(|_, _| Reply::json(200, OK_BODY)).await;
    let f = fixture();
    f.upstream_conn("deepseek", "conn-ds-reasoning", 1, &upstream.url);
    let mut messages = tool_turns();
    messages.push(
        json!({"role":"assistant","content":"done","reasoning_content":"I reasoned about it"}),
    );
    messages.push(json!({"role":"user","content":"continue"}));
    let body = json!({"model":"deepseek/deepseek-flash","messages":messages,"tools":[read_tool("read")]});
    let (status, _, text) = call(&f.app(), "/chat/completions", &body).await;
    assert_eq!(status, 200, "{text}");

    let sent = upstream.bodies.lock()[0].clone();
    assert_eq!(
        sent["messages"][1]["reasoning_content"], " ",
        "assistant tool-call turn needs the placeholder: {sent}"
    );
    assert_eq!(
        sent["messages"][3]["reasoning_content"], "I reasoned about it",
        "replayed reasoning must survive untouched: {sent}"
    );
}

// go: internal/handlers/chat/deepseek_reasoning_inject_test.go::TestHandleAccountFallback_DeepSeekModelOnForeignProvider
#[tokio::test]
async fn deepseek_model_on_foreign_provider_gets_reasoning_placeholder() {
    let upstream = spawn_mock(|_, _| Reply::json(200, OK_BODY)).await;
    let f = fixture();
    f.upstream_conn("sumopod", "conn-sumopod-ds", 1, &upstream.url);
    let mut messages = tool_turns();
    messages.push(json!({"role":"user","content":"continue"}));
    let body =
        json!({"model":"sumopod/deepseek-flash","messages":messages,"tools":[read_tool("read")]});
    let (status, _, text) = call(&f.app(), "/chat/completions", &body).await;
    assert_eq!(status, 200, "{text}");
    let sent = upstream.bodies.lock()[0].clone();
    assert_eq!(sent["messages"][1]["reasoning_content"], " ", "{sent}");
}

fn declared_tool_names(body: &Value) -> Vec<String> {
    body["tools"]
        .as_array()
        .map(|tools| {
            tools
                .iter()
                .map(|tool| {
                    tool["name"]
                        .as_str()
                        .or_else(|| tool["function"]["name"].as_str())
                        .unwrap_or_default()
                        .to_owned()
                })
                .collect()
        })
        .unwrap_or_default()
}

fn duplicate_bash_tools() -> Value {
    json!([
        {"type":"function","function":{"name":"Bash","description":"first"}},
        {"type":"function","function":{"name":"Bash","description":"duplicate"}}
    ])
}

// go: internal/handlers/chat/deepseek_tool_dedupe_test.go::TestHandleAccountFallback_DeepSeekDuplicateToolsCollapsed
#[tokio::test]
async fn deepseek_duplicate_tools_collapsed() {
    let upstream = spawn_mock(|_, _| Reply::ok("ok")).await;
    let f = fixture();
    f.upstream_conn("deepseek", "conn-ds-dup", 1, &upstream.url);
    let body = json!({"model":"deepseek/deepseek-chat","messages":[{"role":"user","content":"hi"}],"tools":duplicate_bash_tools()});
    let (status, _, text) = call(&f.app(), "/chat/completions", &body).await;
    assert_eq!(status, 200, "{text}");
    let names = declared_tool_names(&upstream.bodies.lock()[0]);
    assert_eq!(names.join(","), "Bash");
}

// go: internal/handlers/chat/deepseek_tool_dedupe_test.go::TestHandleAccountFallback_NonDeepSeekDuplicateToolsUntouched
#[tokio::test]
async fn non_deepseek_duplicate_tools_untouched() {
    let upstream = spawn_mock(|_, _| Reply::ok("ok")).await;
    let f = fixture();
    f.upstream_conn("groq", "conn-groq-dup", 1, &upstream.url);
    let body = json!({"model":"groq/llama-3.3-70b-versatile","messages":[{"role":"user","content":"hi"}],"tools":duplicate_bash_tools()});
    let (status, _, text) = call(&f.app(), "/chat/completions", &body).await;
    assert_eq!(status, 200, "{text}");
    let names = declared_tool_names(&upstream.bodies.lock()[0]);
    assert_eq!(names.join(","), "Bash,Bash");
}

const UPSTREAM_JSON: &str = r#"{"id":"resp-ok","choices":[{"message":{"content":"hello"}}],"usage":{"prompt_tokens":5,"completion_tokens":2}}"#;

// go: internal/handlers/chat/failover_retry_test.go::TestHandleAccountFallback_PinnedRetryableWalksRotation
#[tokio::test]
async fn pinned_retryable_walks_rotation() {
    for (name, status) in [("429 rate limit", 429), ("500 upstream fault", 500)] {
        let failing = spawn_mock(move |_, _| {
            Reply::json(
                status,
                r#"{"error":{"message":"upstream refused","type":"upstream_error"}}"#,
            )
        })
        .await;
        let healthy = spawn_mock(|_, _| Reply::json(200, UPSTREAM_JSON)).await;
        let f = fixture();
        f.upstream_conn("deepseek", "conn-pinned", 0, &failing.url);
        f.upstream_conn("deepseek", "conn-ok", 1, &healthy.url);
        let (code, _, text) = post(
            &f.app(),
            "/chat/completions",
            &chat("deepseek/deepseek-chat"),
            &[("x-connection-id", "conn-pinned")],
        )
        .await;
        assert_eq!(code, 200, "{name}: the pin must not end the turn: {text}");
        assert_eq!(failing.hits(), 1, "{name}: pinned account hits");
        assert_eq!(
            healthy.hits(),
            1,
            "{name}: the rotation was not walked"
        );
    }
}

// go: internal/handlers/chat/failover_retry_test.go::TestHandleAccountFallback_TransportFailureWalksRotation
#[tokio::test]
async fn transport_failure_walks_rotation() {
    let healthy = spawn_mock(|_, _| Reply::json(200, UPSTREAM_JSON)).await;
    let f = fixture();
    // Port 1 on loopback refuses immediately: a transport failure with no upstream answer.
    f.upstream_conn("deepseek", "conn-dead", 0, "http://127.0.0.1:1");
    f.upstream_conn("deepseek", "conn-ok", 1, &healthy.url);
    let (status, _, text) = call(&f.app(), "/chat/completions", &chat("deepseek/deepseek-chat")).await;
    assert_eq!(status, 200, "a transport failure must not end the turn: {text}");
    assert_eq!(healthy.hits(), 1);
}

// go: internal/handlers/chat/failover_retry_test.go::TestHandleAccountFallback_PinnedEgressRefusalFailsClosed
#[tokio::test]
async fn pinned_egress_refusal_fails_closed() {
    let sibling = spawn_mock(|_, _| Reply::json(200, UPSTREAM_JSON)).await;
    let f = fixture();
    let pool = f
        .repo
        .insert_proxy_pool_data(&busbar_db::repo::ProxyPoolData {
            name: "inactive".into(),
            proxy_url: "http://127.0.0.1:1".into(),
            no_proxy: String::new(),
            r#type: "http".into(),
            strict_proxy: false,
            last_tested_at: None,
            last_error: None,
            is_active: Some(false),
        })
        .expect("insert pool");
    let pool_id = pool["id"].as_str().expect("pool id");
    let pinned = json!({
        "apiKey": "sk-pinned", "baseUrl": "https://api.deepseek.com",
        "proxyPoolId": pool_id
    });
    f.insert_conn("deepseek", "conn-pinned", 0, &pinned.to_string());
    f.upstream_conn("deepseek", "conn-sibling", 1, &sibling.url);
    let (status, _, text) = post(
        &f.app(),
        "/chat/completions",
        &chat("deepseek/deepseek-chat"),
        &[("x-connection-id", "conn-pinned")],
    )
    .await;
    assert_eq!(status, 502, "the pinned egress refusal must fail the request closed: {text}");
    assert!(text.contains("proxy"), "want the proxy-egress refusal: {text}");
    assert_eq!(
        sibling.hits(),
        0,
        "the refusal must not walk to another egress"
    );
}

// go: internal/handlers/chat/fallback_client_closed_test.go::TestHandleAccountFallback_ClientCancelReports499
#[tokio::test]
async fn client_cancel_reports_499_and_live_request_keeps_upstream_status() {
    // A live request keeps the status its upstream produced.
    let down = spawn_mock(|_, _| Reply::json(502, r#"{"error":"upstream down"}"#)).await;
    let f = fixture();
    f.upstream_conn("deepseek", "conn-cancel", 1, &down.url);
    let (status, _, _) = call(&f.app(), "/chat/completions", &chat("deepseek/deepseek-chat")).await;
    assert_eq!(status, 502, "a live request keeps its upstream status");

    // A client that hangs up mid-flight is recorded as 499, never as a 502 upstream error.
    let slow = spawn_mock(|_, _| Reply::ok("late").after(Duration::from_millis(80))).await;
    let f = fixture();
    f.upstream_conn("deepseek", "conn-cancel", 1, &slow.url);
    let app = f.app();
    let aborted = tokio::time::timeout(
        Duration::from_millis(20),
        call(&app, "/chat/completions", &chat("deepseek/deepseek-chat")),
    )
    .await;
    assert!(aborted.is_err(), "the request should still be in flight when the client leaves");
    tokio::time::sleep(Duration::from_millis(150)).await;
    let detail = f.last_detail();
    assert_eq!(detail["response"]["status"], 499, "{detail}");
}

// go: internal/handlers/chat/e2e_integration_test.go::TestE2E_Streaming_MetricsAndUsage
#[tokio::test]
async fn e2e_streaming_records_metrics_and_usage() {
    let frames = concat!(
        "data: {\"id\":\"chatcmpl-stream-e2e\",\"choices\":[{\"delta\":{\"content\":\"Hello \"}}]}\n\n",
        "data: {\"id\":\"chatcmpl-stream-e2e\",\"choices\":[{\"delta\":{\"content\":\"world!\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":25,\"completion_tokens\":12,\"prompt_tokens_details\":{\"cached_tokens\":5}}}\n\n",
        "data: [DONE]\n\n"
    );
    let upstream = spawn_mock(move |_, _| Reply {
        status: 200,
        headers: vec![("content-type".into(), "text/event-stream".into())],
        body: frames.into(),
        delay: Duration::from_millis(30),
    })
    .await;
    let f = fixture();
    f.upstream_conn("bn", "conn-e2e-stream", 1, &upstream.url);
    let body = json!({"model":"bn/claude-sonnet-4.5","messages":[{"role":"user","content":"Hello world, please generate a response"}],"stream":true});
    let (status, _, text) = call(&f.app(), "/chat/completions", &body).await;
    assert_eq!(status, 200, "{text}");
    assert!(text.contains("Hello ") && text.contains("world!"), "{text}");

    let prompt = f.scalar_int(
        "SELECT promptTokens FROM usageHistory WHERE provider = 'bn' AND connectionId = 'conn-e2e-stream' ORDER BY rowid DESC LIMIT 1",
    );
    let completion = f.scalar_int(
        "SELECT completionTokens FROM usageHistory WHERE provider = 'bn' AND connectionId = 'conn-e2e-stream' ORDER BY rowid DESC LIMIT 1",
    );
    assert!(prompt > 0, "promptTokens = {prompt}");
    assert!(completion > 0, "completionTokens = {completion}");

    let detail = f.last_detail();
    let ttft = detail["latency"]["ttft"].as_i64().unwrap_or_default();
    let total = detail["latency"]["total"].as_i64().unwrap_or_default();
    assert!(ttft > 0, "expected TTFT > 0ms, got {ttft}ms: {detail}");
    assert!(total >= ttft, "total {total}ms < ttft {ttft}ms");
    assert!(detail["tokens"]["cached_tokens"].as_i64().unwrap_or(-1) >= 0, "{detail}");
}

// go: internal/handlers/chat/e2e_integration_test.go::TestE2E_NonStreaming_PromptTokensDetails
#[tokio::test]
async fn e2e_non_streaming_prompt_tokens_details() {
    let upstream = spawn_mock(|_, _| {
        Reply::json(
            200,
            r#"{"id":"chatcmpl-nonstream","object":"chat.completion","choices":[{"message":{"role":"assistant","content":"Non-stream answer"}}],"usage":{"prompt_tokens":100,"completion_tokens":40,"total_tokens":140,"prompt_tokens_details":{"cached_tokens":30}}}"#,
        )
    })
    .await;
    let f = fixture();
    f.upstream_conn("openai", "conn-e2e-json", 1, &upstream.url);
    let body = json!({"model":"openai/gpt-4o","messages":[{"role":"user","content":"Hi"}],"stream":false});
    let (status, _, text) = call(&f.app(), "/chat/completions", &body).await;
    assert_eq!(status, 200, "{text}");
    assert_eq!(
        f.scalar_int("SELECT promptTokens FROM usageHistory WHERE provider = 'openai' AND connectionId = 'conn-e2e-json' ORDER BY rowid DESC LIMIT 1"),
        100
    );
    assert_eq!(
        f.scalar_int("SELECT completionTokens FROM usageHistory WHERE provider = 'openai' AND connectionId = 'conn-e2e-json' ORDER BY rowid DESC LIMIT 1"),
        40
    );
    assert_eq!(f.last_detail()["tokens"]["cached_tokens"], 30);
}
