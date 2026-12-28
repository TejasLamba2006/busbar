//! The executor end to end against a mock Zed cloud: Go's `ForwardZed` tests plus the behaviors
//! the stand-in got wrong (real streaming, usage, one mint, the Google path, error frames).

use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::StreamExt;
use busbar_core::{ClientFormat, Error};
use busbar_providers::registry::{AuthScheme, ProviderFormat};
use serde_json::{Value, json};
use tokio::sync::Semaphore;

use super::ZedExecutor;
use super::test_server::{Probe, Reply};
use crate::{ExecBody, ExecRequest, ExecResponse, Executor, Upstream};

const WAIT: Duration = Duration::from_secs(10);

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

/// One request whose credentials are unique to `tag`, so the process-wide token cache cannot leak
/// a token across tests.
fn request(
    base: &str,
    tag: &str,
    model: &str,
    body: Value,
    client_format: ClientFormat,
    stream: bool,
) -> ExecRequest {
    let conn_data = json!({
        "userId": "493663",
        "organizationId": format!("org_{tag}"),
        "systemId": format!("sys_{tag}"),
        "allowPrivateNetworking": true,
    });
    ExecRequest {
        stream_recovery_enabled: false,
        stream_length_continuation_enabled: false,
        provider: "zed".into(),
        model: model.into(),
        upstream: Upstream {
            url: format!("{base}/completions"),
            format: ProviderFormat::OpenAi,
            auth_header: Some("Authorization".into()),
            auth_scheme: AuthScheme::Bearer,
            headers: Vec::new(),
        },
        credential: format!(r#"{{"version":2,"id":"client_token_{tag}","token":"acct-{tag}"}}"#),
        body,
        stream,
        client_format,
        connection_id: String::new(),
        auth_type: "oauth".into(),
        api_key_id: String::new(),
        session_id: "session-1".into(),
        conn_data: conn_data.as_object().unwrap().clone(),
        proxy_url: None,
        started: Instant::now() - Duration::from_millis(50),
    }
}

fn chat(model: &str) -> Value {
    let mut body: Value = serde_json::from_str(CHAT_BODY).unwrap();
    body["model"] = json!(model);
    body
}

async fn run(req: ExecRequest) -> ExecResponse {
    ZedExecutor.execute(req).await.expect("execute")
}

/// The whole body, however the executor delivered it.
async fn collect(body: ExecBody) -> String {
    match body {
        ExecBody::Buffered(bytes) => String::from_utf8(bytes.to_vec()).unwrap(),
        ExecBody::Stream(mut stream) => {
            let mut out = String::new();
            while let Some(chunk) = tokio::time::timeout(WAIT, stream.next())
                .await
                .expect("stream stalled")
            {
                out.push_str(&String::from_utf8_lossy(&chunk.expect("stream error")));
            }
            out
        }
    }
}

fn lines(events: &[Value]) -> String {
    events.iter().map(|event| format!("{event}\n")).collect()
}

fn delta(text: &str) -> Value {
    json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":text}})
}

fn anthropic_first() -> String {
    lines(&[
        json!({"type":"message_start","message":{"id":"msg_1","type":"message","role":"assistant","model":"claude-haiku-5-5","content":[],"usage":{"input_tokens":7,"output_tokens":1}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        delta("ALPHA"),
    ])
}

fn anthropic_rest() -> String {
    lines(&[
        delta("BRAVO"),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":4}}),
        json!({"type":"message_stop"}),
        json!({"status":"stream_ended"}),
    ])
}

async fn next_text(stream: &mut crate::ByteStream) -> Option<String> {
    let chunk = tokio::time::timeout(WAIT, stream.next())
        .await
        .expect("stream stalled")?;
    Some(String::from_utf8_lossy(&chunk.expect("stream error")).into_owned())
}

/// The client holds the first delta while the upstream is still parked before its second frame.
async fn first_delta_precedes_second(client_format: ClientFormat, tag: &str, terminal: &str) {
    let gate = Arc::new(tokio::sync::Notify::new());
    let (first, rest) = (anthropic_first(), anthropic_rest());
    let upstream_gate = gate.clone();
    let probe = Probe::start(move |_| Reply::Gated {
        first: first.clone(),
        gate: upstream_gate.clone(),
        rest: rest.clone(),
    })
    .await;
    let body = match client_format {
        ClientFormat::Claude => json!({"model":"claude-haiku-5-5","max_tokens":64,"stream":true,
            "messages":[{"role":"user","content":"hi"}]}),
        ClientFormat::Responses => json!({"model":"claude-haiku-5-5","stream":true,"input":"hi"}),
        ClientFormat::Chat => chat("claude-haiku-5-5"),
    };
    let response = run(request(
        &probe.base,
        tag,
        "claude-haiku-5-5",
        body,
        client_format,
        true,
    ))
    .await;
    let metrics = response.metrics.clone();
    let ExecBody::Stream(mut stream) = response.body else {
        panic!("a streaming ask must stream");
    };
    let mut seen = String::new();
    while !seen.contains("ALPHA") {
        seen.push_str(
            &next_text(&mut stream)
                .await
                .expect("stream ended before the first delta"),
        );
    }
    assert!(
        !seen.contains("BRAVO"),
        "second delta arrived with the first:\n{seen}"
    );
    // The upstream sends nothing more until the client has read the first delta.
    gate.notify_one();
    while let Some(text) = next_text(&mut stream).await {
        seen.push_str(&text);
    }
    assert!(seen.contains("BRAVO"), "{seen}");
    assert!(seen.contains(terminal), "missing {terminal}:\n{seen}");
    let usage = metrics.usage().expect("usage reported");
    assert_eq!(
        (usage.prompt_tokens, usage.completion_tokens),
        (7, 4),
        "{seen}"
    );
    assert!(metrics.ttft_ms() > 0);
}

#[tokio::test]
async fn first_delta_reaches_a_chat_client_before_the_second() {
    first_delta_precedes_second(ClientFormat::Chat, "gate_chat", "data: [DONE]").await;
}

#[tokio::test]
async fn first_delta_reaches_a_messages_client_before_the_second() {
    first_delta_precedes_second(ClientFormat::Claude, "gate_messages", "message_stop").await;
}

#[tokio::test]
async fn first_delta_reaches_a_responses_client_before_the_second() {
    first_delta_precedes_second(
        ClientFormat::Responses,
        "gate_responses",
        "response.completed",
    )
    .await;
}

// go: internal/proxy/executor/zed_test.go::TestForwardZedTwoStageAuth
#[tokio::test]
async fn go_forward_zed_two_stage_auth() {
    let probe = Probe::start(|_| Reply::sse(CLAUDE_SSE)).await;
    let req = request(
        &probe.base,
        "auth",
        "claude-haiku-5-5",
        chat("claude-haiku-5-5"),
        ClientFormat::Chat,
        true,
    );
    let blob = req.credential.clone();
    collect(run(req).await.body).await;
    probe.seen(|seen| {
        // Layer 1: the credential blob verbatim, the org in the body, the system id header.
        assert_eq!(seen.token_calls, 1);
        assert_eq!(seen.token_method, "POST");
        assert_eq!(seen.token_auth, format!("493663 {blob}"));
        assert_eq!(seen.token_system, "sys_auth");
        assert_eq!(seen.token_body["organization_id"], "org_auth");
        // Layer 2: a Bearer token, never the account pair.
        assert_eq!(seen.completion_calls, 1);
        assert!(seen.completion_auth[0].starts_with("Bearer "));
        assert_eq!(seen.completion_system, "sys_auth");
        assert_eq!(
            seen.completion_accept,
            "application/x-ndjson, text/event-stream, */*"
        );
        assert_eq!(seen.envelope["provider"], "anthropic");
        assert_eq!(seen.envelope["model"], "claude-haiku-5-5");
        assert_eq!(seen.envelope["thread_id"], "session-1");
    });
}

// go: internal/proxy/executor/zed_test.go::TestForwardZedAnthropicStreamTranslation
#[tokio::test]
async fn go_forward_zed_anthropic_stream_translation() {
    let probe = Probe::start(|_| Reply::sse(CLAUDE_SSE)).await;
    let req = request(
        &probe.base,
        "stream",
        "claude-haiku-5-5",
        chat("claude-haiku-5-5"),
        ClientFormat::Chat,
        true,
    );
    let response = run(req).await;
    let metrics = response.metrics.clone();
    let out = collect(response.body).await;
    assert!(out.contains(r#""role":"assistant""#), "{out}");
    assert!(out.contains("Hello from Zed"), "{out}");
    assert!(out.contains("data: [DONE]"), "{out}");
    for line in out.lines().map(str::trim) {
        let Some(payload) = line
            .strip_prefix("data: ")
            .filter(|payload| *payload != "[DONE]")
        else {
            continue;
        };
        let chunk: Value =
            serde_json::from_str(payload).unwrap_or_else(|error| panic!("{error}: {line}"));
        assert!(
            chunk.get("choices").is_some(),
            "not an OpenAI chunk: {line}"
        );
    }
    assert!(metrics.ttft_ms() > 0, "TTFT was never recorded");
    let usage = metrics.usage().unwrap();
    assert_eq!((usage.prompt_tokens, usage.completion_tokens), (7, 4));
}

// go: internal/proxy/executor/zed_test.go::TestForwardZedNonStreamAggregatesSSE
#[tokio::test]
async fn go_forward_zed_non_stream_aggregates_sse() {
    let probe = Probe::start(|_| Reply::sse(CLAUDE_SSE)).await;
    let body = json!({"model":"claude-haiku-5-5","messages":[{"role":"user","content":"hi"}]});
    let response = run(request(
        &probe.base,
        "nonstream",
        "claude-haiku-5-5",
        body,
        ClientFormat::Chat,
        false,
    ))
    .await;
    let metrics = response.metrics.clone();
    let completion: Value = serde_json::from_str(&collect(response.body).await).unwrap();
    assert_eq!(completion["choices"].as_array().unwrap().len(), 1);
    assert_eq!(
        completion["choices"][0]["message"]["content"],
        "Hello from Zed"
    );
    let usage = metrics.usage().unwrap();
    assert_eq!((usage.prompt_tokens, usage.completion_tokens), (7, 4));
}

#[tokio::test]
async fn non_stream_messages_and_responses_clients_get_their_own_document() {
    let probe = Probe::start(|_| Reply::sse(CLAUDE_SSE)).await;
    let body = json!({"model":"claude-haiku-5-5","max_tokens":64,"messages":[{"role":"user","content":"hi"}]});
    let message: Value = serde_json::from_str(
        &collect(
            run(request(
                &probe.base,
                "doc_messages",
                "claude-haiku-5-5",
                body,
                ClientFormat::Claude,
                false,
            ))
            .await
            .body,
        )
        .await,
    )
    .unwrap();
    assert_eq!(message["type"], "message");
    assert_eq!(message["content"][0]["text"], "Hello from Zed");
    // The Messages body reached the Anthropic wire as it was, not converted twice.
    probe.seen(|seen| {
        assert_eq!(
            seen.envelope["provider_request"]["messages"][0]["content"][0]["text"],
            "hi"
        )
    });

    let body = json!({"model":"claude-haiku-5-5","input":"hi"});
    let response: Value = serde_json::from_str(
        &collect(
            run(request(
                &probe.base,
                "doc_responses",
                "claude-haiku-5-5",
                body,
                ClientFormat::Responses,
                false,
            ))
            .await
            .body,
        )
        .await,
    )
    .unwrap();
    assert_eq!(response["object"], "response");
    assert!(
        response.to_string().contains("Hello from Zed"),
        "{response}"
    );
}

// go: internal/proxy/executor/zed_test.go::TestForwardZedRefreshesTokenOn401
#[tokio::test]
async fn go_forward_zed_refreshes_token_on_401() {
    let probe = Probe::start(|attempt| {
        if attempt == 1 {
            Reply::status(401, r#"{"error":"token expired"}"#)
        } else {
            Reply::sse(CLAUDE_SSE)
        }
    })
    .await;
    let req = request(
        &probe.base,
        "retry",
        "claude-haiku-5-5",
        chat("claude-haiku-5-5"),
        ClientFormat::Chat,
        true,
    );
    let out = collect(run(req).await.body).await;
    probe.seen(|seen| {
        assert_eq!(seen.token_calls, 2, "cold mint + 401 refresh");
        assert_eq!(seen.completion_calls, 2, "original + replay");
        assert!(
            seen.completion_auth
                .iter()
                .all(|auth| auth.starts_with("Bearer "))
        );
    });
    assert!(out.contains("Hello from Zed"), "{out}");
}

#[tokio::test]
async fn an_expired_token_header_refreshes_the_token_too() {
    let probe = Probe::start(|attempt| {
        if attempt == 1 {
            Reply::Plain {
                status: 403,
                content_type: "application/json",
                body: "{}".into(),
                headers: vec![("x-zed-expired-token", "true")],
            }
        } else {
            Reply::sse(CLAUDE_SSE)
        }
    })
    .await;
    let req = request(
        &probe.base,
        "expired_header",
        "claude-haiku-5-5",
        chat("claude-haiku-5-5"),
        ClientFormat::Chat,
        true,
    );
    assert!(
        collect(run(req).await.body)
            .await
            .contains("Hello from Zed")
    );
    probe.seen(|seen| assert_eq!(seen.token_calls, 2));
}

// go: internal/proxy/executor/zed_test.go::TestForwardZedSurfacesUpstreamError
#[tokio::test]
async fn go_forward_zed_surfaces_upstream_error() {
    let probe =
        Probe::start(|_| Reply::status(403, r#"{"error":"plan does not include this model"}"#))
            .await;
    let req = request(
        &probe.base,
        "forbidden",
        "claude-haiku-5-5",
        chat("claude-haiku-5-5"),
        ClientFormat::Chat,
        true,
    );
    let response = run(req).await;
    assert_eq!(response.status, 403);
    let body = collect(response.body).await;
    assert!(body.contains("plan does not include this model"), "{body}");
}

#[tokio::test]
async fn a_rejected_account_token_is_relayed_not_replayed() {
    let probe = Probe::rejecting_mint(401, r#"{"error":"bad account token"}"#).await;
    let req = request(
        &probe.base,
        "mint_denied",
        "claude-haiku-5-5",
        chat("claude-haiku-5-5"),
        ClientFormat::Chat,
        true,
    );
    let response = run(req).await;
    assert_eq!(response.status, 401);
    assert!(collect(response.body).await.contains("bad account token"));
    probe.seen(|seen| {
        // One exchange for the catalogue lookup, one for serving; neither is replayed.
        assert_eq!(
            seen.token_calls, 2,
            "a refused account token is not replayed"
        );
        assert_eq!(seen.completion_calls, 0);
    });
}

// go: internal/proxy/executor/zed_test.go::TestForwardZedOpenAIBranch
#[tokio::test]
async fn go_forward_zed_openai_branch() {
    let responses_sse = r#"event: response.output_text.delta
data: {"type":"response.output_text.delta","delta":"hi"}

event: response.completed
data: {"type":"response.completed","response":{"id":"resp_2","model":"gpt-5.6-luna","status":"completed","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"hi"}]}],"usage":{"input_tokens":2,"output_tokens":1,"total_tokens":3}}}

"#;
    let probe = Probe::start(move |_| Reply::sse(responses_sse)).await;
    let body =
        json!({"model":"gpt-5.6-luna","stream":true,"messages":[{"role":"user","content":"hi"}]});
    let response = run(request(
        &probe.base,
        "openai",
        "gpt-5.6-luna",
        body,
        ClientFormat::Chat,
        true,
    ))
    .await;
    let metrics = response.metrics.clone();
    let out = collect(response.body).await;
    probe.seen(|seen| assert_eq!(seen.envelope["provider"], "open_ai"));
    assert!(out.contains(r#""choices""#), "{out}");
    assert!(out.contains("hi"), "{out}");
    let usage = metrics.usage().unwrap();
    assert_eq!((usage.prompt_tokens, usage.completion_tokens), (2, 1));
}

#[tokio::test]
async fn open_ai_wire_non_stream_folds_the_response_stream() {
    let responses_sse = r#"data: {"type":"response.output_text.delta","delta":"hi"}

data: {"type":"response.completed","response":{"id":"resp_2","model":"gpt-5.6-luna","status":"completed","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"hi"}]}],"usage":{"input_tokens":2,"output_tokens":1,"total_tokens":3}}}

"#;
    let probe = Probe::start(move |_| Reply::sse(responses_sse)).await;
    let body = json!({"model":"gpt-5.6-luna","messages":[{"role":"user","content":"hi"}]});
    let response = run(request(
        &probe.base,
        "openai_whole",
        "gpt-5.6-luna",
        body,
        ClientFormat::Chat,
        false,
    ))
    .await;
    let metrics = response.metrics.clone();
    let completion: Value = serde_json::from_str(&collect(response.body).await).unwrap();
    assert_eq!(completion["choices"][0]["message"]["content"], "hi");
    assert_eq!(metrics.usage().unwrap().prompt_tokens, 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ten_parallel_requests_mint_one_token() {
    let mint = Arc::new(Semaphore::new(0));
    let probe = Probe::start_with(|_| Reply::sse(CLAUDE_SSE), None, Some(mint.clone())).await;
    let tasks: Vec<_> = (0..10)
        .map(|_| {
            let body =
                json!({"model":"claude-haiku-5-5","messages":[{"role":"user","content":"hi"}]});
            let req = request(
                &probe.base,
                "parallel",
                "claude-haiku-5-5",
                body,
                ClientFormat::Chat,
                false,
            );
            tokio::spawn(async move { ZedExecutor.execute(req).await })
        })
        .collect();
    // Hold the first mint until every other request has had the chance to start its own.
    while probe.seen(|seen| seen.token_calls) == 0 {
        tokio::task::yield_now().await;
    }
    for _ in 0..500 {
        tokio::task::yield_now().await;
    }
    mint.add_permits(100);
    for task in tasks {
        let response = task.await.unwrap().expect("execute");
        assert_eq!(response.status, 200);
        assert!(collect(response.body).await.contains("Hello from Zed"));
    }
    probe.seen(|seen| {
        assert_eq!(seen.token_calls, 1, "parallel requests must share one mint");
        assert_eq!(seen.completion_calls, 10);
    });
}

#[tokio::test]
async fn a_cached_token_serves_the_next_request_without_a_mint() {
    let probe = Probe::start(|_| Reply::sse(CLAUDE_SSE)).await;
    for _ in 0..2 {
        let req = request(
            &probe.base,
            "cached",
            "claude-haiku-5-5",
            chat("claude-haiku-5-5"),
            ClientFormat::Chat,
            true,
        );
        collect(run(req).await.body).await;
    }
    probe.seen(|seen| assert_eq!(seen.token_calls, 1));
}

const GEMINI_LINES: &str = concat!(
    r#"{"candidates":[{"content":{"parts":[{"text":"PO"}],"role":"model"}}]}"#,
    "\n",
    r#"{"event":{"candidates":[{"content":{"parts":[{"text":"NG"}],"role":"model"}}]}}"#,
    "\n",
    r#"{"candidates":[{"finishReason":"STOP","content":{"parts":[]}}],"usageMetadata":{"promptTokenCount":9,"candidatesTokenCount":4}}"#,
    "\n",
);

#[tokio::test]
async fn a_google_model_takes_the_google_path() {
    let probe = Probe::start(|_| Reply::ndjson(GEMINI_LINES)).await;
    let body = json!({"model":"gemini-3.8-flash","stream":true,"messages":[{"role":"user","content":"hi"}]});
    let response = run(request(
        &probe.base,
        "google",
        "gemini-3.8-flash",
        body,
        ClientFormat::Chat,
        true,
    ))
    .await;
    let metrics = response.metrics.clone();
    let out = collect(response.body).await;
    probe.seen(|seen| {
        assert_eq!(seen.envelope["provider"], "google");
        assert!(seen.envelope["provider_request"]["contents"].is_array());
        assert!(
            seen.envelope["provider_request"]["generationConfig"]["maxOutputTokens"].is_number()
        );
    });
    assert!(out.contains("PO") && out.contains("NG"), "{out}");
    assert!(out.contains("data: [DONE]"), "{out}");
    let usage = metrics.usage().unwrap();
    assert_eq!((usage.prompt_tokens, usage.completion_tokens), (9, 4));
}

#[tokio::test]
async fn a_catalogue_google_model_without_a_gemini_prefix_takes_the_google_path() {
    let models = r#"{"models":[{"id":"mystery-flash","provider":"google","is_disabled":false}]}"#;
    let probe = Probe::start_with(|_| Reply::ndjson(GEMINI_LINES), Some(models), None).await;
    let body = json!({"model":"mystery-flash","messages":[{"role":"user","content":"hi"}]});
    let response = run(request(
        &probe.base,
        "google_catalog",
        "mystery-flash",
        body,
        ClientFormat::Chat,
        false,
    ))
    .await;
    let metrics = response.metrics.clone();
    let completion: Value = serde_json::from_str(&collect(response.body).await).unwrap();
    probe.seen(|seen| assert_eq!(seen.envelope["provider"], "google"));
    assert_eq!(completion["choices"][0]["message"]["content"], "PONG");
    assert_eq!(metrics.usage().unwrap().prompt_tokens, 9);
}

#[tokio::test]
async fn a_zed_failed_status_reaches_each_client_as_an_error() {
    let lines = format!(
        "{}{}",
        anthropic_first(),
        lines(&[
            json!({"status":{"failed":{"message":"quota exceeded"}}}),
            delta("NEVER")
        ])
    );
    let probe = Probe::start(move |_| Reply::ndjson(&lines)).await;
    let chat_out = collect(
        run(request(
            &probe.base,
            "err_chat",
            "claude-haiku-5-5",
            chat("claude-haiku-5-5"),
            ClientFormat::Chat,
            true,
        ))
        .await
        .body,
    )
    .await;
    assert!(chat_out.contains("ALPHA"), "{chat_out}");
    assert!(
        chat_out.contains("[Zed error] quota exceeded"),
        "{chat_out}"
    );
    assert!(chat_out.trim_end().ends_with("data: [DONE]"), "{chat_out}");
    assert!(!chat_out.contains("NEVER"), "{chat_out}");

    let body = json!({"model":"claude-haiku-5-5","max_tokens":64,"stream":true,"messages":[{"role":"user","content":"hi"}]});
    let messages_out = collect(
        run(request(
            &probe.base,
            "err_messages",
            "claude-haiku-5-5",
            body,
            ClientFormat::Claude,
            true,
        ))
        .await
        .body,
    )
    .await;
    assert!(messages_out.contains("ALPHA"), "{messages_out}");
    assert!(
        messages_out.contains("[Zed error] quota exceeded"),
        "{messages_out}"
    );
    assert!(
        messages_out.contains(r#""type":"error""#) || messages_out.contains("event: error"),
        "{messages_out}"
    );

    let body = json!({"model":"claude-haiku-5-5","stream":true,"input":"hi"});
    let responses_out = collect(
        run(request(
            &probe.base,
            "err_responses",
            "claude-haiku-5-5",
            body,
            ClientFormat::Responses,
            true,
        ))
        .await
        .body,
    )
    .await;
    assert!(
        responses_out.contains("[Zed error] quota exceeded"),
        "{responses_out}"
    );
}

#[tokio::test]
async fn an_upstream_error_event_is_reported_in_band() {
    let lines = format!(
        "{}{}",
        anthropic_first(),
        lines(&[
            json!({"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}})
        ])
    );
    let probe = Probe::start(move |_| Reply::ndjson(&lines)).await;
    let out = collect(
        run(request(
            &probe.base,
            "inband",
            "claude-haiku-5-5",
            chat("claude-haiku-5-5"),
            ClientFormat::Chat,
            true,
        ))
        .await
        .body,
    )
    .await;
    assert!(out.contains("Overloaded"), "{out}");
}

#[tokio::test]
async fn a_failed_status_fails_a_non_stream_ask_as_an_upstream_error() {
    let lines = lines(&[json!({"type":"error","error":{"message":"Overloaded"}})]);
    let probe = Probe::start(move |_| Reply::ndjson(&lines)).await;
    let body = json!({"model":"claude-haiku-5-5","messages":[{"role":"user","content":"hi"}]});
    let result = ZedExecutor
        .execute(request(
            &probe.base,
            "nonstream_err",
            "claude-haiku-5-5",
            body,
            ClientFormat::Chat,
            false,
        ))
        .await;
    match result {
        Err(Error::Upstream { status: 502, body }) => {
            assert!(body.contains("Overloaded"), "{body}")
        }
        Ok(response) => panic!("served status {}", response.status),
        Err(error) => panic!("{error}"),
    }
}

#[tokio::test]
async fn an_unknown_model_and_missing_credentials_fail_before_any_call() {
    let probe = Probe::start(|_| Reply::sse(CLAUDE_SSE)).await;
    let unknown = ZedExecutor
        .execute(request(
            &probe.base,
            "unknown",
            "llama-9",
            chat("llama-9"),
            ClientFormat::Chat,
            true,
        ))
        .await;
    assert!(
        matches!(unknown, Err(Error::Upstream { status: 400, .. })),
        "{:?}",
        unknown.err()
    );
    let mut req = request(
        &probe.base,
        "nocreds",
        "claude-haiku-5-5",
        chat("claude-haiku-5-5"),
        ClientFormat::Chat,
        true,
    );
    req.conn_data.remove("userId");
    let missing = ZedExecutor.execute(req).await;
    assert!(
        matches!(missing, Err(Error::Upstream { status: 401, .. })),
        "{:?}",
        missing.err()
    );
    probe.seen(|seen| assert_eq!(seen.completion_calls, 0));
}

#[test]
fn the_origin_keeps_the_port_and_falls_back_to_zed_cloud() {
    use super::exec::origin_of;
    assert_eq!(
        origin_of("http://127.0.0.1:4141/completions"),
        "http://127.0.0.1:4141"
    );
    assert_eq!(
        origin_of("https://cloud.example.com/completions"),
        "https://cloud.example.com"
    );
    assert_eq!(origin_of(""), "https://cloud.zed.dev");
    assert_eq!(origin_of("not a url"), "https://cloud.zed.dev");
}
