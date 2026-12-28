//! Go chat handler tests, batch c09: guardrail schema, Responses endpoint, rotation weights, route
//! headers and routing tags.

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use bytes::Bytes;
use busbar_db::SqlExt;
use busbar_db::repo::GuardrailPolicy;
use busbar_db::settings::ProviderStrategy;
use serde_json::{Value, json};

use crate::common::{Fixture, Reply, call, chat, conn_used, fixture, spawn_mock};
use crate::support::post;

const CODEX_MODEL: &str = "codex/gpt-6-astra";
const CHAT_MODEL: &str = "openai/gpt-4o-mini";
const CHAT_SSE: &str = "data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"pong\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
const NATIVE_DONE: &str = "event: response.completed\ndata: {\"type\":\"response.completed\"}\n\n";

fn sse(body: &str) -> Reply {
    Reply {
        headers: vec![("content-type".into(), "text/event-stream".into())],
        ..Reply::json(200, body)
    }
}

fn chat_json(content: &str) -> Reply {
    Reply::json(
        200,
        &json!({"id":"c1","model":"fake","choices":[{"index":0,"message":{"role":"assistant","content":content},"finish_reason":"stop"}],"usage":{"prompt_tokens":11,"completion_tokens":4}}).to_string(),
    )
}

/// Go `rotationFixture`-style pool: a connection row with a rotation stamp.
fn stamped(id: &str, stamp: &str, consecutive: Option<i64>) -> busbar_db::repo::ProviderConnection {
    let mut row = conn_used(id, stamp);
    row.consecutive_use_count = consecutive;
    row
}

/// A recording upstream: path and raw body of every request, SSE answer.
struct Recorder {
    url: String,
    seen: Arc<parking_lot::Mutex<Vec<(String, String)>>>,
}

async fn spawn_recorder(content_type: &'static str, payload: &'static str) -> Recorder {
    let seen = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let log = seen.clone();
    let app = Router::new().fallback(move |request: Request<Body>| {
        let log = log.clone();
        async move {
            let path = request.uri().path().to_owned();
            let raw = axum::body::to_bytes(request.into_body(), 1 << 24)
                .await
                .unwrap_or_default();
            log.lock().push((path, String::from_utf8_lossy(&raw).into_owned()));
            axum::response::Response::builder()
                .header(header::CONTENT_TYPE, content_type)
                .body(Body::from(payload))
                .expect("recorder reply")
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("address"));
    tokio::spawn(async move { axum::serve(listener, app).await.expect("recorder") });
    Recorder { url, seen }
}

/// An SSE upstream whose frames arrive after the given delays; `stall` keeps the stream open for good.
async fn spawn_timed_sse(chunks: Vec<(Duration, &'static str)>, stall: bool) -> String {
    let app = Router::new().fallback(move |_: Request<Body>| {
        let chunks = chunks.clone();
        async move {
            let stream = async_stream::stream! {
                for (delay, text) in chunks {
                    tokio::time::sleep(delay).await;
                    yield Ok::<Bytes, std::io::Error>(Bytes::from(text));
                }
                if stall {
                    futures::future::pending::<()>().await;
                }
            };
            axum::response::Response::builder()
                .header(header::CONTENT_TYPE, "text/event-stream")
                .body(Body::from_stream(stream))
                .expect("timed reply")
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("address"));
    tokio::spawn(async move { axum::serve(listener, app).await.expect("timed upstream") });
    url
}

/// A mock upstream's request bodies, as they reached it.
fn sent(mock: &crate::common::Mock) -> Vec<Value> {
    mock.bodies.lock().clone()
}

// go: internal/handlers/chat/reset_delay_test.go::TestBlockAntigravityModelUntil_Safety
#[test]
fn an_antigravity_block_covers_the_whole_model_family() {
    use chrono::{Duration as Span, Utc};
    use busbar_chat::lanes::antigravity::{block_model_until, is_model_blocked};

    // The 3.7 family shares one backend id across its tiers, so a block on one tier blocks it all.
    let (conn, model) = ("c09-block-safety", "gemini-3.7-flash-low");
    assert!(!is_model_blocked(conn, model), "not blocked initially");
    block_model_until(conn, model, Utc::now() + Span::hours(1));
    assert!(is_model_blocked(conn, model), "{model} must be blocked");
    assert!(
        is_model_blocked(conn, "gemini-3.7-flash-tiered"),
        "the canonical backend must be blocked too"
    );
    block_model_until(conn, "gemini-3.7-flash-high", Utc::now() - Span::minutes(1));
    assert!(
        !is_model_blocked(conn, "gemini-3.7-flash-high"),
        "an expired reset must not block"
    );
}

fn schema_request(model: &str) -> Value {
    json!({
        "model": model,
        "messages": [{"role": "user", "content": "name a city"}],
        "stream": false,
        "response_format": {"type": "json_schema", "json_schema": {
            "name": "answer", "strict": true,
            "schema": {
                "type": "object",
                "properties": {"city": {"type": "string"}},
                "required": ["city"],
                "additionalProperties": false
            }
        }}
    })
}

fn schema_log_actions(f: &Fixture) -> Vec<String> {
    f.flush();
    f.db
        .with(|c| {
            let mut stmt = c
                .prepare("SELECT action FROM guardrail_logs WHERE detector = 'json_schema' AND direction = 'outbound'")
                .db()?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(0)).db()?;
            rows.collect::<rusqlite::Result<Vec<_>>>().db()
        })
        .expect("guardrail log rows")
}

/// One schema-bearing request through the real route against an upstream that answers with `content`.
async fn run_schema_request(content: &str, policy: &str) -> (StatusCode, String, Fixture) {
    let reply = Reply::json(
        200,
        &json!({"choices":[{"index":0,"message":{"role":"assistant","content":content},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}}).to_string(),
    );
    let upstream = spawn_mock(move |_, _| reply.clone()).await;
    let f = fixture();
    f.upstream_conn("openai", "conn-schema", 0, &upstream.url);
    f.combo("schema-combo", &["openai/gpt-4o-mini"], "fallback");
    if !policy.is_empty() {
        f.repo
            .create_guardrail_policy(&GuardrailPolicy {
                id: "pol-schema".into(),
                tenant_id: "default".into(),
                scope: "global".into(),
                scope_id: String::new(),
                name: "schema-guard".into(),
                enabled: 1,
                config: serde_json::from_str(policy).expect("policy config"),
                created_at: String::new(),
                updated_at: String::new(),
                extra: Default::default(),
            })
            .expect("policy");
    }
    let (status, _, body) = call(&f.app(), "/chat/completions", &schema_request("schema-combo")).await;
    (status, body, f)
}

// go: internal/handlers/chat/response_schema_guardrail_test.go::TestResponseSchemaFlagsViolatingAnswerWithoutPolicy
#[tokio::test]
async fn a_schema_violation_without_a_policy_passes_through_and_is_logged() {
    let (status, body, f) = run_schema_request(r#"{"city":123}"#, "").await;
    assert_eq!(status, 200, "pass-through under the default flag action: {body}");
    assert!(body.contains("city"), "violating answer did not reach the client: {body}");
    assert_eq!(schema_log_actions(&f), ["log_only"]);
}

// go: internal/handlers/chat/response_schema_guardrail_test.go::TestResponseSchemaBlocksViolatingAnswerUnderPolicy
#[tokio::test]
async fn a_schema_violation_under_a_block_policy_is_refused() {
    let (status, body, _) = run_schema_request(r#"{"city":123}"#, r#"{"detectors":["json_schema"],"action":"block"}"#).await;
    assert_eq!(status, 451, "{body}");
    assert!(!body.contains("city"), "the violating content reached the client: {body}");
}

// go: internal/handlers/chat/response_schema_guardrail_test.go::TestResponseSchemaPassesConformingAnswer
#[tokio::test]
async fn a_conforming_answer_passes_a_block_policy_without_an_audit_row() {
    let (status, body, f) = run_schema_request(r#"{"city":"Paris"}"#, r#"{"detectors":["json_schema"],"action":"block"}"#).await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("Paris"), "conforming answer did not reach the client: {body}");
    assert!(schema_log_actions(&f).is_empty());
}

// go: internal/handlers/chat/response_schema_guardrail_test.go::TestResponseSchemaBlocksNonJSONContent
#[tokio::test]
async fn non_json_content_under_a_block_policy_is_refused() {
    let (status, body, _) = run_schema_request("The city is Paris.", r#"{"detectors":["json_schema"],"action":"block"}"#).await;
    assert_eq!(status, 451, "{body}");
    assert!(!body.contains("Paris"), "the non-JSON content reached the client: {body}");
}

// go: internal/handlers/chat/responses_combo_conversion_test.go::TestEnsureResponsesChatBodyConvertsForChatUpstream
#[tokio::test]
async fn a_responses_request_for_a_chat_upstream_is_converted_and_bridged_back() {
    let upstream = spawn_mock(|_, _| chat_json("pong")).await;
    let f = fixture();
    f.upstream_conn("openai", "c09-convert", 0, &upstream.url);
    let request = json!({"model": CHAT_MODEL, "input": "ping", "reasoning": {"effort": "low"}});
    let (status, _, out) = call(&f.app(), "/responses", &request).await;
    assert_eq!(status, 200, "{out}");
    let bodies = sent(&upstream);
    assert!(bodies[0].get("messages").is_some(), "converted body has no messages: {}", bodies[0]);
    assert!(bodies[0].get("input").is_none(), "converted body still carries input: {}", bodies[0]);
    assert!(out.contains(r#""object":"response""#) && !out.contains("chat.completion"), "the Responses bridge was not marked: {out}");
}

// go: internal/handlers/chat/responses_combo_conversion_test.go::TestEnsureResponsesChatBodySkipsResponsesUpstream
#[tokio::test]
async fn a_responses_request_for_a_responses_upstream_is_not_rewritten() {
    let upstream = spawn_mock(|_, _| sse(NATIVE_DONE)).await;
    let f = fixture();
    f.upstream_conn("codex", "c09-skip", 0, &format!("{}/responses", upstream.url));
    let (status, _, out) = call(&f.app(), "/responses", &json!({"model": CODEX_MODEL, "input": "ping"})).await;
    assert_eq!(status, 200, "{out}");
    let bodies = sent(&upstream);
    assert_eq!(bodies[0]["input"], "ping", "Responses-native body was rewritten: {}", bodies[0]);
    assert!(bodies[0].get("messages").is_none(), "{}", bodies[0]);
    assert!(out.contains("response.completed") && !out.contains("chat.completion"), "{out}");
}

// go: internal/handlers/chat/responses_combo_conversion_test.go::TestEnsureResponsesChatBodyNoOpForNonResponsesClient
#[tokio::test]
async fn a_chat_client_body_is_not_rewritten_and_not_bridged() {
    let upstream = spawn_mock(|_, _| chat_json("pong")).await;
    let f = fixture();
    f.upstream_conn("openai", "c09-noop", 0, &upstream.url);
    let request = json!({"model": "openai/gpt-4o", "messages": [{"role": "user", "content": "ping"}]});
    let (status, _, out) = call(&f.app(), "/chat/completions", &request).await;
    assert_eq!(status, 200, "{out}");
    let bodies = sent(&upstream);
    assert_eq!(bodies[0]["messages"], json!([{"role": "user", "content": "ping"}]), "{}", bodies[0]);
    assert_eq!(bodies[0]["model"], "gpt-4o");
    assert!(bodies[0].get("input").is_none());
    assert!(!out.contains(r#""object":"response""#), "a Chat client must not get a bridge: {out}");
}

// go: internal/handlers/chat/responses_combo_conversion_test.go::TestHandleResponses_ComboConvertsForNonResponsesMemberAfterNativeFirst
#[tokio::test]
async fn a_combo_converts_for_a_chat_member_after_a_native_first_member_fails() {
    let down = spawn_mock(|_, _| Reply::json(500, "{}")).await;
    let up = spawn_mock(|_, _| chat_json("from second")).await;
    let f = fixture();
    f.upstream_conn("codex", "c09-native-down", 0, &format!("{}/responses", down.url));
    f.upstream_conn("openai", "c09-chat-up", 0, &up.url);
    f.combo("responses-native-combo", &[CODEX_MODEL, CHAT_MODEL], "fallback");
    let (status, _, out) = call(&f.app(), "/responses", &json!({"model": "responses-native-combo", "input": "hi"})).await;
    assert_eq!(status, 200, "{out}");
    let bodies = sent(&up);
    assert!(bodies[0].get("messages").is_some(), "chat fallback member never received a Chat Completions body: {}", bodies[0]);
    assert!(bodies[0].get("input").is_none(), "Responses input[] leaked to the chat fallback member: {}", bodies[0]);
    assert!(out.contains("from second"), "combo did not fall back to the healthy member: {out}");
    assert!(!out.contains("chat.completion"), "combo answer left the Responses wire format: {out}");
}

// go: internal/handlers/chat/responses_context_error_test.go::TestResponsesContextLengthExceededStreaming
#[tokio::test]
async fn context_overflow_reaches_a_responses_client_in_its_own_format() {
    use busbar_chat::retry::{PassRetry, UpstreamFailure};
    let error = json!({"code": "context_length_exceeded", "message": "Your input exceeds the context window of this model. Please adjust your input and try again.", "type": "invalid_request_error"});

    let frame = busbar_translator::responses::format_responses_failed_sse(&error);
    assert!(frame.contains("event: response.failed"), "{frame}");
    assert!(frame.contains(r#""code":"context_length_exceeded""#), "{frame}");

    let failure = UpstreamFailure::new(400, json!({"error": error}).to_string());
    let read = |response: axum::response::Response| async move {
        let (parts, body) = response.into_parts();
        let bytes = axum::body::to_bytes(body, 1 << 20).await.expect("body");
        (parts, String::from_utf8_lossy(&bytes).into_owned())
    };

    let (parts, body) = read(PassRetry::default().write_error(true, true, &failure)).await;
    assert_eq!(parts.status, 200, "an SSE terminal event rides a 200: {body}");
    let content_type = parts.headers[header::CONTENT_TYPE].to_str().expect("content type");
    assert!(content_type.starts_with("text/event-stream"), "{content_type}");
    assert!(body.contains("event: response.failed"), "{body}");
    assert!(body.contains(r#""code":"context_length_exceeded""#), "{body}");
    assert!(body.contains(r#""status":"failed""#), "{body}");

    let (parts, body) = read(PassRetry::default().write_error(false, true, &failure)).await;
    assert_eq!(parts.status, 400, "{body}");
    let content_type = parts.headers[header::CONTENT_TYPE].to_str().expect("content type");
    assert!(content_type.starts_with("application/json"), "{content_type}");
    assert!(!body.contains("event: response.failed"), "no SSE frame in a non-streaming reply: {body}");
    assert!(body.contains(r#""code":"context_length_exceeded""#), "{body}");
}

// go: internal/handlers/chat/responses_missing_role_test.go::TestHandleResponses_RolelessMessageIsRejectedLocally
#[tokio::test]
async fn a_roleless_message_is_refused_before_any_provider_call() {
    for (name, input, parameter) in [
        ("typed message with no role", r#"[{"type":"message","content":[{"type":"input_text","text":"hi"}]}]"#, "input[0].role"),
        ("typed message with null role", r#"[{"type":"message","role":null,"content":"hi"}]"#, "input[0].role"),
        ("typed message with empty role", r#"[{"type":"message","role":"","content":"hi"}]"#, "input[0].role"),
        ("typeless item with content and no role", r#"[{"content":"hi"}]"#, "input[0].role"),
        ("roleless item at a later index", r#"[{"type":"message","role":"user","content":"ok"},{"content":"hi"}]"#, "input[1].role"),
    ] {
        let upstream = spawn_mock(|_, _| sse("data: [DONE]\n\n")).await;
        let f = fixture();
        f.upstream_conn("openai", "c09-roleless", 0, &upstream.url);
        let body = format!(r#"{{"model":"{CHAT_MODEL}","input":{input},"stream":true}}"#);
        let request: Value = serde_json::from_str(&body).expect("request");
        let (status, _, out) = call(&f.app(), "/responses", &request).await;
        assert_eq!(status, 400, "{name}: {out}");
        assert!(out.contains(&format!("Missing required parameter: '{parameter}'")), "{name}: error body should name {parameter}: {out}");
        assert_eq!(upstream.hits(), 0, "{name}: upstream was called despite the local refusal");
    }
}

// go: internal/handlers/chat/responses_missing_role_test.go::TestHandleResponses_ValidRolesStillBridge
#[tokio::test]
async fn well_formed_inputs_still_bridge_to_the_chat_lane() {
    let upstream = spawn_mock(|_, _| sse("data: [DONE]\n\n")).await;
    let f = fixture();
    f.upstream_conn("openai", "c09-roles-ok", 0, &upstream.url);
    for (name, input) in [
        ("typed message", r#"[{"type":"message","role":"user","content":[{"type":"input_text","text":"hi"}]}]"#),
        ("droid typeless item with role", r#"[{"role":"user","content":"hi"}]"#),
        ("tool call and result", r#"[{"type":"function_call","call_id":"c1","name":"f","arguments":"{}"},{"type":"function_call_output","call_id":"c1","output":"x"}]"#),
        ("bare string", r#""hi""#),
    ] {
        let before = upstream.hits();
        let body = format!(r#"{{"model":"{CHAT_MODEL}","input":{input},"stream":true}}"#);
        let request: Value = serde_json::from_str(&body).expect("request");
        let (status, _, out) = call(&f.app(), "/responses", &request).await;
        assert_eq!(status, 200, "{name}: {out}");
        assert!(upstream.hits() > before, "{name}: upstream was never contacted: the request was refused locally");
        let last = sent(&upstream).pop().expect("a request body");
        assert!(last.get("messages").is_some(), "{name}: request reached the chat upstream unbridged: {last}");
    }
}

// go: internal/handlers/chat/responses_missing_role_test.go::TestHandleResponses_RolelessInputReachesNativeUpstream
#[tokio::test]
async fn a_roleless_input_is_the_native_upstreams_business() {
    let upstream = spawn_mock(|_, _| sse(NATIVE_DONE)).await;
    let f = fixture();
    f.upstream_conn("codex", "c09-roleless-native", 0, &format!("{}/responses", upstream.url));
    let request = json!({"model": CODEX_MODEL, "input": [{"type": "message", "content": "hi"}], "stream": true});
    let (status, _, out) = call(&f.app(), "/responses", &request).await;
    assert_eq!(status, 200, "{out}");
    assert_eq!(upstream.hits(), 1);
    let bodies = sent(&upstream);
    assert!(bodies[0].get("input").is_some() && bodies[0].get("messages").is_none(), "native upstream did not receive the request unconverted: {}", bodies[0]);
}

/// A connection whose stall watchdog is short enough for a test.
fn stall_conn(f: &Fixture, id: &str, url: &str) {
    f.insert_conn(
        "openai",
        id,
        0,
        &json!({"apiKey": "sk-stall", "baseUrl": url, "allowPrivateNetworking": true, "stallTimeoutMs": 250}).to_string(),
    );
}

// go: internal/handlers/chat/responses_stall_test.go::TestHandleResponses_NonStreamingStalledSSEFails502
#[tokio::test]
async fn a_stalled_event_stream_fails_a_buffered_reply_with_502() {
    let first = "data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"partial\"}}]}\n\n";
    let url = spawn_timed_sse(vec![(Duration::ZERO, first)], true).await;
    let f = fixture();
    stall_conn(&f, "c09-stall", &url);
    let app = f.app();
    let reply = tokio::time::timeout(
        Duration::from_secs(10),
        call(&app, "/responses", &json!({"model": CHAT_MODEL, "input": "ping"})),
    )
    .await
    .expect("the buffered reply never returned after the upstream stalled mid-stream: the client hangs");
    let (status, _, body) = reply;
    assert_eq!(status, 502, "{body}");
    assert!(body.contains("stalled while buffering"), "expected the stall wording in the error body: {body}");
}

// go: internal/handlers/chat/responses_stall_test.go::TestHandleResponses_NonStreamingFoldedSSEStillServed
#[tokio::test]
async fn a_slow_but_flowing_event_stream_still_folds_into_one_response() {
    let url = spawn_timed_sse(
        vec![
            (Duration::ZERO, "data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"pon\"}}]}\n\n"),
            (Duration::from_millis(100), "data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"g\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n"),
        ],
        false,
    )
    .await;
    let f = fixture();
    stall_conn(&f, "c09-fold", &url);
    let (status, _, out) = call(&f.app(), "/responses", &json!({"model": CHAT_MODEL, "input": "ping"})).await;
    assert_eq!(status, 200, "{out}");
    assert!(out.contains("pong") && out.contains(r#""status":"completed""#), "folded reply lost its content: {out}");
}

// go: internal/handlers/chat/responses_test.go::TestHandleResponses_ChatUpstreamIsBridged
#[tokio::test]
async fn a_chat_upstream_is_bridged_both_ways() {
    let upstream = spawn_mock(|_, _| sse(CHAT_SSE)).await;
    let f = fixture();
    f.upstream_conn("openai", "c09-bridge", 0, &upstream.url);
    let request = json!({"model": CHAT_MODEL, "input": [{"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]}], "stream": true});
    let (status, _, out) = call(&f.app(), "/responses", &request).await;
    assert_eq!(status, 200, "{out}");
    let bodies = sent(&upstream);
    assert!(bodies[0].get("messages").is_some(), "upstream never received a Chat Completions body: {}", bodies[0]);
    assert!(bodies[0].get("input").is_none(), "Responses input[] leaked to a chat upstream: {}", bodies[0]);
    assert!(out.contains("event: response.output_text.delta") && out.contains("pong"), "client did not receive Responses text events:\n{out}");
    assert!(out.contains("event: response.completed"), "stream was never closed with response.completed:\n{out}");
}

// go: internal/handlers/chat/responses_test.go::TestHandleResponses_NativeUpstreamIsNotTranslated
#[tokio::test]
async fn a_native_responses_upstream_keeps_the_request_and_its_events() {
    let upstream = spawn_mock(|_, _| {
        sse("event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"pong\"}\n\nevent: response.completed\ndata: {\"type\":\"response.completed\"}\n\n")
    })
    .await;
    let f = fixture();
    f.upstream_conn("codex", "c09-native", 0, &format!("{}/responses", upstream.url));
    let request = json!({"model": CODEX_MODEL, "input": [{"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]}], "stream": true});
    let (status, _, out) = call(&f.app(), "/responses", &request).await;
    assert_eq!(status, 200, "{out}");
    let bodies = sent(&upstream);
    assert!(bodies[0].get("input").is_some(), "native upstream lost its input[] payload: {}", bodies[0]);
    assert!(bodies[0].get("messages").is_none(), "request was translated for a Responses-native upstream: {}", bodies[0]);
    assert!(out.contains("response.output_text.delta"), "native events were not relayed:\n{out}");
}

// go: internal/handlers/chat/responses_test.go::TestHandleResponses_NonStreamingAnswersWithResponseObject
#[tokio::test]
async fn a_non_streaming_client_gets_one_response_object() {
    let upstream = spawn_mock(|_, _| chat_json("pong")).await;
    let f = fixture();
    f.upstream_conn("openai", "c09-json", 0, &upstream.url);
    let (status, _, out) = call(&f.app(), "/responses", &json!({"model": CHAT_MODEL, "input": "ping"})).await;
    assert_eq!(status, 200, "{out}");
    assert!(!out.contains("chat.completion"), "Chat Completions body reached a Responses client:\n{out}");
    for want in [r#""object":"response""#, r#""status":"completed""#, "pong"] {
        assert!(out.contains(want), "missing {want} in the response body:\n{out}");
    }
}

// go: internal/handlers/chat/responses_test.go::TestHandleResponsesCompact_MarksRequestAndKeepsWireFormat
#[tokio::test]
async fn compaction_reaches_the_compact_endpoint_and_stays_in_responses_format() {
    let upstream = spawn_recorder("text/event-stream", NATIVE_DONE).await;
    let f = fixture();
    f.upstream_conn("codex", "c09-compact", 0, &format!("{}/responses", upstream.url));
    let request = json!({"model": CODEX_MODEL, "input": "compact me", "stream": true});
    let (status, _, out) = call(&f.app(), "/responses/compact", &request).await;
    assert_eq!(status, 200, "{out}");
    let seen = upstream.seen.lock().clone();
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0].0, "/responses/compact", "compaction did not reach the /compact endpoint");
    assert!(!seen[0].1.contains("_compact"), "the compact marker leaked upstream: {}", seen[0].1);
    assert!(!out.contains("chat.completion"), "compact request answered in Chat Completions format:\n{out}");
}

// go: internal/handlers/chat/responses_test.go::TestHandleResponses_ConnectionProblemsAreReported
#[tokio::test]
async fn connection_problems_are_reported_like_chat_completions_does() {
    // A provider with no connection at all is a bad gateway that names the missing connection.
    let f = fixture();
    let (status, _, out) = call(&f.app(), "/responses", &json!({"model": "nonexistent/foo", "input": "hi"})).await;
    assert_eq!(status, 502, "{out}");
    assert!(out.contains("no active connections"), "error should name the missing connection: {out}");

    // A connection with no usable key is refused and nothing is billed upstream.
    let upstream = spawn_mock(|_, _| Reply::json(200, "{}")).await;
    let f = fixture();
    f.insert_conn(
        "openai",
        "c09-nokey",
        1,
        &json!({"apiKey": "", "baseUrl": upstream.url, "allowPrivateNetworking": true}).to_string(),
    );
    let (status, _, out) = call(&f.app(), "/responses", &json!({"model": CHAT_MODEL, "input": "hi"})).await;
    assert_ne!(status, 200, "a connection without credentials must not answer 200: {out}");
    assert_eq!(upstream.hits(), 0, "upstream was called without credentials");
}

// go: internal/handlers/chat/responses_test.go::TestHandleResponses_TokenSaverBypass
#[tokio::test]
async fn the_token_saver_header_opts_a_responses_request_out_of_compression() {
    let repeated = "repeated log line\n".repeat(300);
    let body = json!({
        "model": CODEX_MODEL,
        "input": [{"type": "function_call_output", "call_id": "call_1", "output": repeated}],
        "stream": true
    });
    let run = |header: Option<&'static str>| {
        let (body, repeated) = (body.clone(), repeated.clone());
        async move {
            let upstream = spawn_mock(|_, _| sse(NATIVE_DONE)).await;
            let f = fixture();
            f.upstream_conn("codex", "c09-bypass", 0, &format!("{}/responses", upstream.url));
            f.raw_settings(r#"{"rtkEnabled":true,"rtkDeduplicate":true,"rtkMaxLines":250,"rtkMaxChars":10485760}"#);
            let headers: Vec<(&str, &str)> = header.map(|value| ("x-busbar-token-saver", value)).into_iter().collect();
            let (status, _, out) = post(&f.app(), "/responses", &body, &headers).await;
            assert_eq!(status, 200, "{header:?}: {out}");
            sent(&upstream)[0]["input"][0]["output"] == json!(repeated)
        }
    };
    for value in ["off", "false", "0", "bypass", "OFF", "False", " 0 "] {
        assert!(run(Some(value)).await, "expected body untouched (header={value:?}); RTK compressed the output");
    }
    assert!(!run(None).await, "without the bypass header RTK should compress the repetitive output");
}

// go: internal/handlers/chat/responses_test.go::TestHandleGeminiStream_ResponsesClient
#[tokio::test]
async fn a_gemini_hop_for_a_responses_client_ends_in_responses_events() {
    use busbar_executor::{ExecBody, ExecRequest, Executor, GeminiExecutor, Upstream};
    use busbar_providers::registry::{AuthScheme, ProviderFormat};

    // antigravity wraps each streamed chunk in a {"response": ...} envelope.
    let frames = [
        r#"data: {"response":{"candidates":[{"content":{"role":"model","parts":[{"text":"Hel"}]}}]}}"#,
        r#"data: {"response":{"candidates":[{"content":{"role":"model","parts":[{"text":"lo"}]},"finishReason":"STOP"}]}}"#,
        "",
    ]
    .join("\n\n");
    let upstream = spawn_mock(move |_, _| sse(&frames)).await;
    let request = ExecRequest {
        provider: "antigravity".into(),
        model: "gemini-3-flash".into(),
        upstream: Upstream {
            url: upstream.url.clone(),
            format: ProviderFormat::GeminiNative,
            auth_header: None,
            auth_scheme: AuthScheme::Bearer,
            headers: vec![],
        },
        credential: "ya29.fake".into(),
        body: json!({"model": "gemini-3-flash", "input": "hi", "stream": true}),
        stream: true,
        client_format: busbar_core::ClientFormat::Responses,
        stream_recovery_enabled: false,
        stream_length_continuation_enabled: false,
        connection_id: "c09-gemini-hop".into(),
        auth_type: "oauth".into(),
        api_key_id: String::new(),
        session_id: String::new(),
        conn_data: json!({"projectId": "proj-c09", "allowPrivateNetworking": true})
            .as_object()
            .cloned()
            .expect("connection data"),
        proxy_url: None,
        // TTFT is measured from the request start the executor is handed, not from its own clock.
        started: Instant::now()
            .checked_sub(Duration::from_secs(30))
            .expect("monotonic clock far enough from its origin"),
    };
    let response = GeminiExecutor.execute(request).await.expect("gemini hop");
    assert_eq!(response.status, 200);
    let metrics = response.metrics.clone();
    let ExecBody::Stream(mut stream) = response.body else {
        panic!("the hop must stream");
    };
    let mut out = String::new();
    while let Some(chunk) = futures::StreamExt::next(&mut stream).await {
        out.push_str(&String::from_utf8_lossy(&chunk.expect("chunk")));
    }
    assert!(!out.contains("chat.completion.chunk"), "Chat chunks reached a Responses client:\n{out}");
    assert!(out.contains("event: response.completed"), "gemini hop never closed with response.completed:\n{out}");
    assert!(out.contains(r#""text":"Hello""#), "answer text did not survive the two hops:\n{out}");
    assert!(metrics.ttft_ms() >= 30_000, "TTFT = {}ms, want it measured from the supplied start (~30s)", metrics.ttft_ms());
}

// go: internal/handlers/chat/responses_test.go::TestHandleResponses_SanitizesNullUsageOnResponseCompleted
#[tokio::test]
async fn null_usage_counters_of_a_native_upstream_reach_the_client_as_zero() {
    let upstream = spawn_mock(|_, _| {
        sse("event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"pong\"}\n\nevent: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"total_tokens\":null,\"input_tokens\":null,\"output_tokens\":null}}}\n\n")
    })
    .await;
    let f = fixture();
    f.upstream_conn("codex", "c09-null-usage", 0, &format!("{}/responses", upstream.url));
    let request = json!({"model": CODEX_MODEL, "input": [{"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]}], "stream": true});
    let (status, _, out) = call(&f.app(), "/responses", &request).await;
    assert_eq!(status, 200, "{out}");
    assert!(out.contains("event: response.completed"), "response.completed event missing:\n{out}");
    assert!(!out.contains(r#""total_tokens":null"#) && !out.contains(r#""total_tokens": null"#), "total_tokens was emitted as null:\n{out}");
    for field in ["total_tokens", "input_tokens", "output_tokens"] {
        assert!(
            out.contains(&format!(r#""{field}":0"#)) || out.contains(&format!(r#""{field}": 0"#)),
            "{field} was not sanitized to 0:\n{out}"
        );
    }
}

// go: internal/handlers/chat/responses_test.go::TestHandleResponses_PreservesNonNullUsage
#[tokio::test]
async fn real_usage_counters_of_a_native_upstream_are_untouched() {
    let upstream = spawn_mock(|_, _| {
        sse("event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"pong\"}\n\nevent: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"total_tokens\":154,\"input_tokens\":120,\"output_tokens\":34}}}\n\n")
    })
    .await;
    let f = fixture();
    f.upstream_conn("codex", "c09-real-usage", 0, &format!("{}/responses", upstream.url));
    let request = json!({"model": CODEX_MODEL, "input": [{"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]}], "stream": true});
    let (status, _, out) = call(&f.app(), "/responses", &request).await;
    assert_eq!(status, 200, "{out}");
    assert!(out.contains("event: response.completed"), "response.completed event missing:\n{out}");
    for want in [r#""total_tokens":154"#, r#""input_tokens":120"#, r#""output_tokens":34"#] {
        assert!(out.contains(want), "expected {want} in output:\n{out}");
    }
}

// go: internal/handlers/chat/responses_test.go::TestHandleResponsesCompact_NonObjectBodyIsABadRequest
#[tokio::test]
async fn a_non_object_compact_body_is_a_bad_request() {
    let f = fixture();
    let app = f.app();
    for (name, body) in [("json null", json!(null)), ("bare number", json!(4)), ("bare string", json!("x")), ("bare array", json!([]))] {
        let (status, _, out) = call(&app, "/responses/compact", &body).await;
        assert_eq!(status, 400, "{name}: {out}");
        assert!(out.contains("invalid JSON body"), "{name}: error body should carry the invalid-JSON message: {out}");
    }
    // The control: an object passes the marking and fails downstream on the missing model.
    let (status, _, out) = call(&app, "/responses/compact", &json!({})).await;
    assert_eq!(status, 400, "{out}");
    assert!(out.contains("missing model"), "object body should fail downstream on the missing model: {out}");
}

// go: internal/handlers/chat/responses_test.go::TestHandleResponses_AllowedToolsFailClosed
#[tokio::test]
async fn an_allowed_tools_choice_admitting_no_declared_tool_fails_closed() {
    let upstream = spawn_mock(|_, _| sse("data: [DONE]\n\n")).await;
    let f = fixture();
    f.upstream_conn("openai", "c09-allowed-tools", 0, &upstream.url);
    let request = json!({
        "model": CHAT_MODEL,
        "input": [{"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]}],
        "tools": [{"type": "function", "name": "get_weather", "parameters": {"type": "object"}}],
        "tool_choice": {"type": "allowed_tools", "mode": "auto", "tools": []}
    });
    let (status, _, out) = call(&f.app(), "/responses", &request).await;
    assert_eq!(status, 400, "{out}");
    assert_eq!(upstream.hits(), 0, "provider was contacted despite the fail-closed filter");
}

fn rotation_pool() -> Vec<busbar_db::repo::ProviderConnection> {
    vec![
        stamped("conn-old-slow", "2026-01-01T00:00:00Z", None),
        stamped("conn-new-fast", "2026-01-01T00:01:00Z", None),
        stamped("conn-incumbent", "2026-01-01T00:02:00Z", Some(1)),
    ]
}

fn round_robin(sticky_limit: i64) -> ProviderStrategy {
    ProviderStrategy {
        rotate_strategy: "round-robin".into(),
        sticky_limit,
        ..Default::default()
    }
}

// go: internal/handlers/chat/rotation_latency_weight_test.go::TestRotationWeightedPickBeatsNaiveLRUOnSeededLatencies
#[test]
fn the_weighted_pick_prefers_the_measured_faster_key_every_time() {
    let f = fixture();
    // The naive LRU pick takes conn-old-slow: it carries the oldest stamp.
    f.state.balancer.latency.record("conn-old-slow", 900);
    f.state.balancer.latency.record("conn-new-fast", 100);
    for round in 0..26 {
        let got = f.state.apply_connection_strategy(&mut rotation_pool(), &round_robin(1));
        assert_eq!(got[0].id, "conn-new-fast", "call {round}: weighted pick drifted");
    }
}

// go: internal/handlers/chat/rotation_latency_weight_test.go::TestRotationWeightedPickTieBreaksLeastRecentlyUsed
#[test]
fn equal_latency_rotates_to_the_oldest_stamp() {
    let f = fixture();
    f.state.balancer.latency.record("conn-old-slow", 500);
    f.state.balancer.latency.record("conn-new-fast", 500);
    let got = f.state.apply_connection_strategy(&mut rotation_pool(), &round_robin(1));
    assert_eq!(got[0].id, "conn-old-slow");
}

// go: internal/handlers/chat/rotation_latency_weight_test.go::TestRotationLatencyFreePoolBehavesAsToday
#[test]
fn a_pool_without_latency_samples_keeps_the_lru_order() {
    let f = fixture();
    let got = f.state.apply_connection_strategy(&mut rotation_pool(), &round_robin(1));
    assert_eq!(
        crate::common::ids(&got),
        ["conn-old-slow", "conn-new-fast", "conn-incumbent"],
        "fail-open must match today's LRU order"
    );
}

// go: internal/handlers/chat/rotation_latency_weight_test.go::TestRotationStickyWindowIsNotOverriddenByLatency
#[test]
fn latency_does_not_override_an_unspent_sticky_window() {
    let f = fixture();
    f.state.balancer.latency.record("conn-new-fast", 100);
    let got = f.state.apply_connection_strategy(&mut rotation_pool(), &round_robin(3));
    assert_eq!(got[0].id, "conn-incumbent", "inside the sticky window the incumbent must be kept");
}

// go: internal/handlers/chat/route_headers_test.go::TestRouteHeaders_DispatchIntegration
#[tokio::test]
async fn a_served_combo_reply_names_provider_model_combo_and_attempts() {
    let upstream = spawn_mock(|_, body| {
        if body["model"] == "bad" {
            Reply::json(400, r#"{"error":{"message":"no"}}"#)
        } else {
            chat_json("hello")
        }
    })
    .await;
    let f = fixture();
    f.upstream_conn("openai", "conn-test", 0, &upstream.url);
    f.combo("test-combo", &["openai/bad", "openai/gpt-4o"], "fallback");
    let (status, headers, body) = call(&f.app(), "/chat/completions", &chat("test-combo")).await;
    assert_eq!(status, 200, "{body}");
    let header = |name: &str| headers.get(name).and_then(|value| value.to_str().ok()).map(str::to_owned);
    assert_eq!(header("x-busbar-provider").as_deref(), Some("openai"));
    assert_eq!(header("x-busbar-model").as_deref(), Some("gpt-4o"));
    assert_eq!(header("x-busbar-combo").as_deref(), Some("test-combo"));
    assert_eq!(header("x-busbar-attempts").as_deref(), Some("2"));
}

/// Two deepseek connections, the tagged one at the worse priority, each behind its own upstream.
async fn tagged_pool() -> (Fixture, crate::common::Mock, crate::common::Mock) {
    let eu = spawn_mock(|_, _| Reply::json(200, r#"{"id":"from-tagged","choices":[{"message":{"content":"eu"}}],"usage":{"prompt_tokens":1,"completion_tokens":1}}"#)).await;
    let plain = spawn_mock(|_, _| Reply::json(200, r#"{"id":"from-plain","choices":[{"message":{"content":"plain"}}],"usage":{"prompt_tokens":1,"completion_tokens":1}}"#)).await;
    let f = fixture();
    f.insert_conn(
        "deepseek",
        "conn-eu",
        1,
        &json!({"apiKey": "key-eu", "baseUrl": eu.url, "allowPrivateNetworking": true, "providerSpecificData": {"tags": ["eu"]}}).to_string(),
    );
    f.insert_conn(
        "deepseek",
        "conn-plain",
        0,
        &json!({"apiKey": "key-plain", "baseUrl": plain.url, "allowPrivateNetworking": true}).to_string(),
    );
    (f, eu, plain)
}

fn reply_id(body: &str) -> String {
    let value: Value = serde_json::from_str(body).expect("response JSON");
    value["id"].as_str().unwrap_or_default().to_owned()
}

// go: internal/handlers/chat/routing_tags_handler_test.go::TestChatCompletionsRoutingTagsPickTaggedConnection
#[tokio::test]
async fn a_tagged_request_is_served_by_the_tagged_connection() {
    let (f, eu, plain) = tagged_pool().await;
    let mut request = chat("deepseek/deepseek-chat");
    request["stream"] = json!(false);
    request["metadata"] = json!({"tags": "eu"});
    let (status, _, body) = call(&f.app(), "/chat/completions", &request).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(reply_id(&body), "from-tagged", "a metadata.tags request must be served by the tagged connection");
    assert_eq!((eu.hits(), plain.hits()), (1, 0));
}

// go: internal/handlers/chat/routing_tags_handler_test.go::TestChatCompletionsWithoutTagsKeepsDefaultOrder
#[tokio::test]
async fn an_untagged_request_keeps_the_priority_order() {
    let (f, eu, plain) = tagged_pool().await;
    let mut request = chat("deepseek/deepseek-chat");
    request["stream"] = json!(false);
    let (status, _, body) = call(&f.app(), "/chat/completions", &request).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(reply_id(&body), "from-plain", "an untagged request must keep the default order");
    assert_eq!((eu.hits(), plain.hits()), (0, 1));
}
