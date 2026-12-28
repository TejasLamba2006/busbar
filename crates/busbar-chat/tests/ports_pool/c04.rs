//! Batch of ported Go tests.

use axum::{Router, body::Body, http::{Request, header}};
use bytes::Bytes;
use serde_json::{Value, json};
use tower::ServiceExt;

use std::sync::Arc;

use crate::common::{Fixture, Reply, call, chat, fixture, spawn_mock};

fn sse_reply(status: u16, body: &str) -> Reply {
    Reply {
        status,
        headers: vec![("content-type".into(), "text/event-stream".into())],
        body: body.into(),
        ..Default::default()
    }
}

// go: internal/handlers/chat/forward_test.go::TestForwardRequest_BearerAuth
// go: internal/handlers/chat/forward_test.go::TestForwardRequest_RawAuth
// go: internal/handlers/chat/forward_test.go::TestForwardRequest_NoAuth
// go: internal/handlers/chat/forward_test.go::TestForwardRequest_StaticHeadersApplied
#[tokio::test]
async fn provider_auth_schemes_and_static_headers_reach_the_upstream() {
    let bearer = spawn_mock(|_, _| Reply::ok("bearer")).await;
    let f = fixture();
    let node = "openai-compatible-chat-c04-bearer";
    f.repo.create_provider_node(
        node,
        Some("openai-compatible"),
        Some("Bearer node"),
        json!({"prefix":"bearerc04","apiType":"chat","baseUrl":bearer.url}).as_object().expect("node data"),
    ).expect("create node");
    f.insert_conn(node, "conn-c04-bearer", 1, &json!({"apiKey":"sk-bearer","allowPrivateNetworking":true}).to_string());
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("bearerc04/model")).await;
    assert_eq!(status.as_u16(), 200, "{body}");
    assert_eq!(bearer.headers.lock()[0].get("authorization").map(String::as_str), Some("Bearer sk-bearer"));

    let raw = spawn_mock(|_, _| Reply::json(200, r#"{"id":"msg_1","type":"message","role":"assistant","content":[{"type":"text","text":"raw"}],"stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":1}}"#)).await;
    let f = fixture();
    f.insert_conn("anthropic", "c04-anthropic-raw", 1, &json!({"apiKey":"raw-secret","baseUrl":format!("{}/v1/messages", raw.url),"allowPrivateNetworking":true}).to_string());
    let (status, _, body) = call(&f.app(), "/messages", &json!({"model":"anthropic/claude-sonnet-4-5","max_tokens":16,"messages":[{"role":"user","content":"hi"}]})).await;
    assert_eq!(status.as_u16(), 200, "{body}");
    {
        let headers = raw.headers.lock();
        assert_eq!(headers[0].get("x-api-key").map(String::as_str), Some("raw-secret"));
        assert!(!headers[0].contains_key("authorization"));
    }

    let no_auth = spawn_mock(|_, _| Reply::ok("public")).await;
    let f = fixture();
    f.insert_conn("comfyui", "c04-comfyui-public", 1, &json!({"baseUrl":no_auth.url,"allowPrivateNetworking":true}).to_string());
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("comfyui/model")).await;
    assert_eq!(status.as_u16(), 200, "{body}");
    assert!(!no_auth.headers.lock()[0].contains_key("authorization"));

    let static_headers = spawn_mock(|_, _| Reply::ok("static")).await;
    let f = fixture();
    f.insert_conn("api-airforce", "c04-airforce-static", 1, &json!({"apiKey":"sk-airforce","baseUrl":static_headers.url,"allowPrivateNetworking":true}).to_string());
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("api-airforce/model")).await;
    assert_eq!(status.as_u16(), 200, "{body}");
    let headers = static_headers.headers.lock();
    assert_eq!(headers[0].get("http-referer").map(String::as_str), Some("https://endpoint-proxy.local"));
    assert_eq!(headers[0].get("x-title").map(String::as_str), Some("Endpoint Proxy"));
}

// go: internal/handlers/chat/forward_test.go::TestForwardRequest_NousWireFormat
#[tokio::test]
async fn nous_wire_format_converts_reasoning_only_for_nous_provider() {
    for (name, provider, input, expected, absent) in [
        ("high", "nous", "high", Some("high"), false),
        ("disabled", "nous", "none", None, true),
        ("auto", "nous", "auto", Some("medium"), false),
    ] {
        let upstream = spawn_mock(|_, _| Reply::ok("ok")).await;
        let f = fixture();
        f.insert_conn(
            provider,
            &format!("c04-nous-wire-{name}"),
            1,
            &json!({"apiKey":"key","baseUrl":upstream.url,"allowPrivateNetworking":true}).to_string(),
        );
        let request = json!({"model":"nous/meituan/longcat-2.0:free","messages":[{"role":"user","content":"hi"}],"reasoning_effort":input});
        let (status, _, body) = call(&f.app(), "/chat/completions", &request).await;
        assert_eq!(status.as_u16(), 200, "{name}: {body}");
        let wire = upstream.bodies.lock();
        assert!(wire[0].get("reasoning_effort").is_none(), "{name}: {wire:?}");
        if absent {
            assert!(wire[0].get("reasoning").is_none(), "{name}: {wire:?}");
        } else {
            assert_eq!(wire[0]["reasoning"]["effort"], json!(expected), "{name}: {wire:?}");
            assert_eq!(wire[0]["reasoning"]["enabled"], true, "{name}: {wire:?}");
        }
    }
}
// go: internal/handlers/chat/freepi_ceiling_switch_test.go::TestHandleAccountFallback_FreePiHourlyCeilingSwitchesAccount
#[tokio::test]
async fn freepi_hourly_ceiling_falls_back_to_fresh_account() {
    let spent = spawn_mock(|_, _| {
        Reply::json(429, r#"{"code":"hourly_ceiling","message":"hourly allowance exhausted"}"#)
            .header("retry-after", "2444")
    }).await;
    let fresh = spawn_mock(|_, _| Reply::ok("served by fresh account")).await;
    let f = fixture();
    f.insert_conn("free-pi", "c04-fp-spent", 0, &json!({"apiKey":"jwt-spent","baseUrl":spent.url,"freePiClientVersion":"0.6.28","allowPrivateNetworking":true}).to_string());
    f.insert_conn("free-pi", "c04-fp-fresh", 1, &json!({"apiKey":"jwt-fresh","baseUrl":fresh.url,"freePiClientVersion":"0.6.28","allowPrivateNetworking":true}).to_string());
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("fp/deepseek/deepseek-v4-flash")).await;
    assert_eq!(status.as_u16(), 200, "{body}");
    assert!(body.contains("served by fresh account"), "{body}");
    assert_eq!(spent.hits(), 1);
    assert_eq!(fresh.hits(), 1, "hourly ceiling did not switch accounts");
}

// go: internal/handlers/chat/freepi_ownership_lock_test.go::TestComboLockRetryable_FreePiOwnershipRefusalDoesNotLock
#[tokio::test]
async fn freepi_ownership_refusal_does_not_park_the_account_but_other_403s_do() {
    const NOTICE: &str = "This conversation belongs to another free-pi account. Sharing or rotating accounts isn't allowed; use one account per person.";
    let rows = [
        (
            "200-body or streamed refusal after a failed recovery",
            json!({"error":{"message":format!("free-pi refused the request: this conversation belongs to another account: {NOTICE}"),"type":"upstream_error","code":403}}),
            false,
        ),
        ("non-200 refusal in upstream prose", json!({"error":{"message":NOTICE}}), false),
        (
            "an unrelated 403 still parks the account",
            json!({"error":{"code":"ads_not_showing","message":"Ads aren't showing for this account."}}),
            true,
        ),
    ];
    for (index, (name, body, want_parked)) in rows.into_iter().enumerate() {
        let reply = body.to_string();
        let upstream = spawn_mock(move |_, _| Reply::json(403, &reply)).await;
        let f = fixture();
        let id = format!("c04-fp-lock-{index}");
        f.upstream_conn("free-pi", &id, 1, &upstream.url);
        let combo = format!("c04-fp-lock-combo-{index}");
        f.combo(&combo, &["fp/particle"], "fallback");
        let _ = call(&f.app(), "/chat/completions", &chat(&combo)).await;

        let locked = f.repo.is_connection_model_locked(&id, "particle").expect("model lock");
        let parked = busbar_db::repo::connection_cooldown_until(&f.connection_data(&id)).is_some();
        assert_eq!(locked, want_parked, "{name}: model locked");
        assert_eq!(parked, want_parked, "{name}: account cooldown set");
    }
}

// go: internal/handlers/chat/forward_test.go::TestForwardRequest_NousThinkingNotAppliedToNonNousProvider
#[tokio::test]
async fn non_nous_provider_keeps_top_level_reasoning_effort() {
    // The shared thinking pass (also in Go) normalises the requested level for a reasoning-capable model;
    // what the rows pin is that the Nous nested `reasoning` object never appears off the nous provider.
    for (name, effort, expected) in [("high", "high", "high"), ("auto", "auto", "high"), ("disabled", "none", "none")] {
        let upstream = spawn_mock(|_, _| Reply::ok("ok")).await;
        let f = fixture();
        let provider = "openai-compatible-chat-c04-nous";
        f.repo.create_provider_node(
            provider,
            Some("openai-compatible"),
            Some("C04 Nous-shape node"),
            json!({"prefix":"c04","apiType":"chat","baseUrl":upstream.url}).as_object().expect("node data"),
        ).expect("create custom node");
        f.insert_conn(provider, "conn-c04-nous-shape", 1, &json!({"apiKey":"key","baseUrl":upstream.url,"allowPrivateNetworking":true}).to_string());
        let request = json!({"model":"c04/gpt-5","messages":[{"role":"user","content":"hi"}],"reasoning_effort":effort});
        let (status, _, body) = call(&f.app(), "/chat/completions", &request).await;
        assert_eq!(status.as_u16(), 200, "{name}: {body}");
        let wire = upstream.bodies.lock();
        assert_eq!(wire.len(), 1, "{name}");
        assert_eq!(wire[0]["reasoning_effort"], json!(expected), "{name}: {wire:?}");
        assert!(wire[0].get("reasoning").is_none(), "{name}: {wire:?}");
    }
}

const FREEPI_NOTICE: &str = "This conversation belongs to another Freepi account. Sharing or rotating accounts isn't allowed; use one account per person.";

fn freepi_stream(content: &str, usage: (u32, u32)) -> Reply {
    sse_reply(
        200,
        &format!(
            "data: {{\"id\":\"chatcmpl-fp\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"deepseek-v4.1-flash\",\"choices\":[{{\"index\":0,\"delta\":{{\"role\":\"assistant\",\"content\":{}}},\"finish_reason\":null}}]}}\n\n\
             data: {{\"id\":\"chatcmpl-fp\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"deepseek-v4.1-flash\",\"choices\":[{{\"index\":0,\"delta\":{{}},\"finish_reason\":\"stop\"}}],\"usage\":{{\"prompt_tokens\":{},\"completion_tokens\":{},\"total_tokens\":{}}}}}\n\n\
             data: [DONE]\n\n",
            json!(content),
            usage.0,
            usage.1,
            usage.0 + usage.1
        ),
    )
}

/// Go `freePiOwnerUpstream` / `freePiParkOnceUpstream`: the account that opens a conversation
/// owns it and every other account is refused with the streamed ownership notice.
#[derive(Default)]
struct FreePiState {
    owner: Option<char>,
    park_armed: bool,
    hits: std::collections::HashMap<char, usize>,
    served: std::collections::HashMap<char, usize>,
}

fn freepi_account(state: Arc<parking_lot::Mutex<FreePiState>>, who: char, park_owner_once: bool) -> impl Fn(usize, &Value) -> Reply + Send + Sync + 'static {
    move |_, _| {
        let mut state = state.lock();
        let hits = {
            let hits = state.hits.entry(who).or_default();
            *hits += 1;
            *hits
        };
        if state.owner.is_none() {
            state.owner = Some(who);
            state.park_armed = park_owner_once;
        }
        let owned = state.owner == Some(who);
        let park_now = owned && state.park_armed && hits == 2;
        if owned && !park_now {
            *state.served.entry(who).or_default() += 1;
        }
        if park_now {
            Reply::json(429, r#"{"code":"hourly_ceiling","message":"Our spare capacity is busy right now."}"#)
        } else if !owned {
            freepi_stream(FREEPI_NOTICE, (0, 0))
        } else {
            freepi_stream("comparison done", (10, 3))
        }
    }
}

/// Two free-pi accounts on separate loopback upstreams; `a` has the better priority.
async fn freepi_pair(f: &Fixture, park_owner_once: bool) -> (Arc<parking_lot::Mutex<FreePiState>>, [crate::common::Mock; 2]) {
    let state = Arc::new(parking_lot::Mutex::new(FreePiState::default()));
    let a = spawn_mock(freepi_account(state.clone(), 'a', park_owner_once)).await;
    let b = spawn_mock(freepi_account(state.clone(), 'b', park_owner_once)).await;
    for (who, priority, mock) in [('a', 0, &a), ('b', 1, &b)] {
        f.insert_conn(
            "free-pi",
            &format!("c04-fp-{who}"),
            priority,
            &json!({"apiKey":format!("jwt-{who}"),"baseUrl":mock.url,"freePiClientVersion":"0.6.28","allowPrivateNetworking":true}).to_string(),
        );
    }
    f.raw_settings(r#"{"providerStrategies":{"free-pi":{"rotateStrategy":"round-robin"}}}"#);
    (state, [a, b])
}

/// Ends a park without sleeping: the account cooldown and every model lock are cleared.
fn unpark(f: &Fixture, id: &str) {
    let mut data: serde_json::Map<String, Value> = serde_json::from_str(&f.connection_data(id)).expect("connection data");
    data.retain(|key, _| key != "rateLimitedUntil" && !key.starts_with("modelLock_"));
    f.exec("UPDATE providerConnections SET data = ?1 WHERE id = ?2", vec![Value::Object(data).to_string(), id.into()]);
}

// go: internal/handlers/chat/freepi_multiturn_pin_test.go::TestFreePiLongConversationSurvivesOwnerPark
#[tokio::test]
async fn freepi_pinned_owner_survives_hourly_account_park() {
    let f = fixture();
    let (state, _mocks) = freepi_pair(&f, true).await;
    let turn = |extra: Option<Value>| {
        let mut parts = vec![json!({"type":"text","text":"compare postgres vs mysql"})];
        parts.extend(extra);
        json!({"model":"fp/deepseek/deepseek-v4-flash","stream":true,"max_tokens":100,"messages":[{"role":"user","content":parts}]})
    };

    let (status, _, body) = call(&f.app(), "/messages", &turn(None)).await;
    assert_eq!(status.as_u16(), 200, "turn 1: {body}");
    let owner = state.lock().owner.expect("turn 1 must open the conversation on one account");
    let other = if owner == 'a' { 'b' } else { 'a' };
    let owner_id = format!("c04-fp-{owner}");

    // Turn 2 meets the owner's one-shot park. The turn may fail: what must survive is the pin.
    let _ = call(&f.app(), "/messages", &turn(Some(json!({"type":"tool_result","tool_use_id":"t1","content":"r1"})))).await;
    let fingerprint = busbar_chat::combo::conversation::conversation_fingerprint(&json!({"messages":[{"role":"user","content":[{"type":"text","text":"compare postgres vs mysql"}]}]}));
    assert_eq!(
        f.state.session_affinity.get("free-pi", "deepseek/deepseek-v4-flash", &fingerprint).as_deref(),
        Some(owner_id.as_str()),
        "the park erased the conversation pin"
    );

    unpark(&f, &owner_id);
    let hits_before = state.lock().hits.get(&other).copied().unwrap_or(0);
    let (status, _, body) = call(&f.app(), "/messages", &turn(Some(json!({"type":"tool_result","tool_use_id":"t2","content":"r2"})))).await;
    assert_eq!(status.as_u16(), 200, "turn 3 must go back to the opener: {body}");
    assert!(!body.contains("belongs to another"), "ownership refusal reached the client: {body}");
    let hits_after = state.lock().hits.get(&other).copied().unwrap_or(0);
    assert_eq!(hits_after, hits_before, "the other account was dialled on turn 3: the park erased the pin");
}

// go: internal/handlers/chat/freepi_multiturn_pin_test.go::TestFreePiConversationStaysOnOpeningAccountNoSession
#[tokio::test]
async fn freepi_conversation_without_session_stays_on_opening_account() {
    for (name, path, first, second) in [
        (
            "claude messages lane",
            "/messages",
            json!({"model":"fp/deepseek/deepseek-v4-flash","stream":true,"max_tokens":100,"messages":[{"role":"user","content":[{"type":"text","text":"compare postgres vs mysql"}]}]}),
            json!({"model":"fp/deepseek/deepseek-v4-flash","stream":true,"max_tokens":100,"messages":[{"role":"user","content":[{"type":"text","text":"compare postgres vs mysql"},{"type":"tool_result","tool_use_id":"t1","content":"fresh tool output"}]}]}),
        ),
        (
            "openai chat lane",
            "/chat/completions",
            json!({"model":"fp/deepseek/deepseek-v4-flash","stream":true,"messages":[{"role":"user","content":"compare postgres vs mysql"}]}),
            json!({"model":"fp/deepseek/deepseek-v4-flash","stream":true,"messages":[{"role":"user","content":"compare postgres vs mysql"},{"role":"assistant","content":"tool time"},{"role":"tool","tool_call_id":"t1","content":"fresh tool output"}]}),
        ),
    ] {
        let f = fixture();
        let (state, _mocks) = freepi_pair(&f, false).await;
        for (index, request) in [first, second].iter().enumerate() {
            let (status, _, body) = call(&f.app(), path, request).await;
            assert_eq!(status.as_u16(), 200, "{name} turn {}: {body}", index + 1);
            assert!(!body.contains("belongs to another"), "{name} turn {}: ownership refusal reached the client: {body}", index + 1);
        }
        let state = state.lock();
        let owner = state.owner.unwrap_or_else(|| panic!("{name}: no conversation owner"));
        let other = if owner == 'a' { 'b' } else { 'a' };
        // Background impression calls also hit the mock, so served >= 2 (not ==).
        assert!(state.served.get(&owner).copied().unwrap_or(0) >= 2, "{name}: opening account must serve both turns");
        assert_eq!(state.served.get(&other).copied().unwrap_or(0), 0, "{name}: the conversation moved accounts");
        assert_eq!(state.hits.get(&other).copied().unwrap_or(0), 0, "{name}: turn 2 must go straight back to the opener");
    }
}

// go: internal/handlers/chat/forward_test.go::TestForwardRequest_UpstreamError
#[tokio::test]
async fn forward_reports_upstream_status_and_error_body() {
    let upstream = spawn_mock(|_, _| Reply::json(429, r#"{"error":"rate limited"}"#)).await;
    let f = fixture();
    let provider = "openai-compatible-chat-c04-upstream-error";
    f.repo.create_provider_node(
        provider,
        Some("openai-compatible"),
        Some("C04 upstream error"),
        json!({"prefix":"errc04","apiType":"chat","baseUrl":upstream.url}).as_object().expect("node data"),
    ).expect("create custom node");
    f.insert_conn(provider, "conn-c04-upstream-error", 1, &json!({"apiKey":"key","allowPrivateNetworking":true}).to_string());
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("errc04/model")).await;
    assert_eq!(status.as_u16(), 429, "{body}");
    assert!(body.contains("rate limited"), "upstream error body lost: {body}");
}

// go: internal/handlers/chat/forward_test.go::TestHandleJSONResponse_NonTranslate
#[tokio::test]
async fn chat_json_response_passes_upstream_completion_through() {
    let upstream = spawn_mock(|_, _| Reply::json(200, r#"{"id":"x","object":"chat.completion","choices":[{"index":0,"message":{"role":"assistant","content":"hi"},"finish_reason":"stop"}]}"#)).await;
    let f = fixture();
    f.upstream_conn("openai", "c04-json-passthrough", 0, &upstream.url);
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("openai/gpt-4o")).await;
    assert_eq!(status.as_u16(), 200, "{body}");
    assert_eq!(serde_json::from_str::<Value>(&body).expect("completion JSON"), json!({"id":"x","object":"chat.completion","choices":[{"index":0,"message":{"role":"assistant","content":"hi"},"finish_reason":"stop"}]}));
}

// go: internal/handlers/chat/forward_test.go::TestHandleJSONResponse_Translate
#[tokio::test]
async fn messages_json_response_translates_chat_completion() {
    let upstream = spawn_mock(|_, _| Reply::json(200, r#"{"id":"chatcmpl-test","model":"gpt-4o","choices":[{"index":0,"message":{"role":"assistant","content":"hi"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":1}}"#)).await;
    let f = fixture();
    f.upstream_conn("openai", "c04-json-translate", 0, &upstream.url);
    let (status, _, body) = call(&f.app(), "/messages", &json!({"model":"openai/gpt-4o","max_tokens":16,"messages":[{"role":"user","content":"hello"}]})).await;
    assert_eq!(status.as_u16(), 200, "{body}");
    let response: Value = serde_json::from_str(&body).expect("Messages JSON");
    assert_eq!(response["type"], "message");
    assert_eq!(response["content"][0]["text"], "hi");
}

// go: internal/handlers/chat/forward_test.go::TestHandleStreamResponse_NonTranslate
#[tokio::test]
async fn chat_stream_relays_upstream_frames_verbatim_as_event_stream() {
    let frames = "data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"chunk1\"}}]}\n\ndata: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"chunk2\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
    let upstream = spawn_mock(move |_, _| sse_reply(200, frames)).await;
    let f = fixture();
    f.upstream_conn("openai", "c04-stream-passthrough", 0, &upstream.url);
    let request = json!({"model":"openai/gpt-4o","stream":true,"messages":[{"role":"user","content":"hi"}]});
    let (status, headers, body) = call(&f.app(), "/chat/completions", &request).await;
    assert_eq!(status.as_u16(), 200, "{body}");
    assert_eq!(headers.get(header::CONTENT_TYPE).and_then(|value| value.to_str().ok()), Some("text/event-stream"));
    assert_eq!(body, frames);
}

// go: internal/handlers/chat/forward_test.go::TestForwardRequest_StreamSetsAcceptHeader
#[tokio::test]
async fn chat_stream_asks_for_event_stream_and_captures_terminal_usage() {
    let frames = "data: {\"id\":\"x\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"}}]}\n\ndata: {\"id\":\"x\",\"choices\":[],\"usage\":{\"prompt_tokens\":9,\"completion_tokens\":2,\"prompt_tokens_details\":{\"cached_tokens\":6}}}\n\ndata: [DONE]\n\n";
    let upstream = spawn_mock(move |_, _| sse_reply(200, frames)).await;
    let f = fixture();
    f.upstream_conn("openai", "c04-stream-accept", 0, &upstream.url);
    let request = json!({"model":"openai/gpt-4o","stream":true,"messages":[{"role":"user","content":"hi"}]});
    let (status, headers, body) = call(&f.app(), "/chat/completions", &request).await;
    assert_eq!(status.as_u16(), 200, "{body}");
    assert_eq!(upstream.headers.lock()[0].get("accept").map(String::as_str), Some("text/event-stream"));
    assert_eq!(headers.get(header::CONTENT_TYPE).and_then(|value| value.to_str().ok()), Some("text/event-stream"));
    assert!(body.starts_with("data: {"), "{body}");
    f.flush();
    assert_eq!(f.scalar_int("SELECT promptTokens FROM usageHistory WHERE connectionId = 'c04-stream-accept'"), 9);
    assert_eq!(f.last_detail()["tokens"]["cached_tokens"], 6);
}

// go: internal/handlers/chat/forward_test.go::TestHandleStreamResponse_Translate
#[tokio::test]
async fn messages_stream_translates_chat_delta() {
    let upstream = spawn_mock(|_, _| sse_reply(200, "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n")).await;
    let f = fixture();
    f.upstream_conn("openai", "c04-stream-translate", 0, &upstream.url);
    let request = json!({"model":"openai/gpt-4o","max_tokens":16,"stream":true,"messages":[{"role":"user","content":"hello"}]});
    let (status, _, body) = call(&f.app(), "/messages", &request).await;
    assert_eq!(status.as_u16(), 200, "{body}");
    assert!(body.contains("content_block_delta"), "{body}");
    assert!(body.contains("hi"), "{body}");
}

#[tokio::test]
async fn responses_stream_delivers_content_after_an_active_upstream_pause() {
    let app = Router::new().fallback(|request: axum::extract::Request| async move {
        let _ = axum::body::to_bytes(request.into_body(), 1 << 20).await;
        let stream = async_stream::stream! {
            yield Ok::<Bytes, std::io::Error>(Bytes::from_static(
                b"data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"chunk1\"}}]}\n\n"
            ));
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            yield Ok::<Bytes, std::io::Error>(Bytes::from_static(
                b"data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"chunk2\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n"
            ));
        };
        axum::response::Response::builder()
            .header(header::CONTENT_TYPE, "text/event-stream")
            .body(Body::from_stream(stream))
            .expect("upstream stream")
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let upstream = format!("http://{}", listener.local_addr().expect("address"));
    tokio::spawn(async move { axum::serve(listener, app).await.expect("upstream") });

    let f = fixture();
    f.upstream_conn("openai", "c04-active-pause", 0, &upstream);
    let request = json!({"model":"openai/gpt-4o","input":"hello","stream":true});
    let (status, _, body) = call(&f.app(), "/responses", &request).await;
    assert_eq!(status.as_u16(), 200, "{body}");
    assert!(body.contains("chunk1"), "{body}");
    assert!(body.contains("chunk2"), "{body}");
    assert!(body.contains("event: response.completed"), "{body}");
}

// go: internal/handlers/chat/gemini_v1beta_postcommit_test.go::TestGeminiGenerateContent_PostCommitErrorIsOneEnvelope
#[tokio::test]
async fn gemini_post_commit_upstream_error_is_one_google_envelope() {
    let upstream = spawn_mock(|_, _| {
        Reply::json(
            200,
            concat!(
                "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"model\":\"some-model\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"partial\"}}]}\n\n",
                "data: {\"error\":{\"message\":\"upstream event stream carried an error: quota exhausted\",\"type\":\"server_error\",\"code\":\"upstream_error\"}}\n\n",
                "data: [DONE]\n\n"
            ),
        )
        .header("content-type", "text/event-stream")
    })
    .await;
    let f = fixture();
    let provider = "openai-compatible-chat-gemini-c04";
    f.upstream_conn(
        provider,
        "conn-gemini-c04",
        1,
        &format!("{}/v1/chat/completions", upstream.url),
    );
    f.repo
        .create_provider_node(
            provider,
            Some("openai-compatible"),
            Some("Gemini C04"),
            json!({
                "prefix": "gpc",
                "apiType": "openai-compatible",
                "baseUrl": format!("{}/v1/chat/completions", upstream.url)
            }).as_object().expect("node data"),
        )
        .expect("create Gemini-compatible node");

    let response = f
        .app()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1beta/models/gpc/some-model:streamGenerateContent")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"contents":[{"role":"user","parts":[{"text":"hi"}]}]})
                        .to_string(),
                ))
                .expect("Gemini request"),
        )
        .await
        .expect("Gemini route");
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .expect("Gemini stream body");
    let raw = String::from_utf8(bytes.to_vec()).expect("UTF-8 stream");
    assert!(!raw.contains("[DONE]"), "unexpected done sentinel: {raw:?}");
    assert!(!raw.contains("event: error"), "unexpected OpenAI error event: {raw:?}");
    assert!(raw.contains("partial"), "preceding content was lost: {raw:?}");

    let envelopes = raw
        .split("\n\n")
        .map(str::trim)
        .filter(|frame| !frame.is_empty() && !frame.starts_with("data:"))
        .collect::<Vec<_>>();
    assert_eq!(envelopes.len(), 1, "expected one terminal envelope: {raw:?}");
    let envelope: Value = serde_json::from_str(envelopes[0]).expect("bare Google error envelope");
    assert_eq!(envelope["error"]["code"], 502);
    assert_eq!(envelope["error"]["status"], "UNAVAILABLE");
    assert!(
        envelope["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("quota exhausted")),
        "provider error text missing: {envelope}"
    );
}

// go: internal/handlers/chat/gemini_v1beta_test.go::TestGeminiStreamGenerateContent_ErrorPathHasNoKeepAlive
#[tokio::test]
async fn gemini_precommit_stream_error_stays_json_without_keepalive() {
    let upstream = spawn_mock(|_, _| {
        Reply::json(429, r#"{"error":{"message":"slow down"}}"#)
    })
    .await;
    let f = fixture();
    let provider = "openai-compatible-chat-gemini-precommit-c04";
    f.repo.create_provider_node(
        provider,
        Some("openai-compatible"),
        Some("Gemini precommit C04"),
        json!({"prefix":"gerrc04","apiType":"openai-compatible","baseUrl":format!("{}/v1/chat/completions", upstream.url)}).as_object().expect("node data"),
    ).expect("create custom node");
    f.insert_conn(provider, "conn-gemini-precommit-c04", 1, &json!({"apiKey":"key","allowPrivateNetworking":true}).to_string());
    let response = f.app().oneshot(
        Request::builder()
            .method("POST")
            .uri("/v1beta/models/gerrc04/some-model:streamGenerateContent")
            .header("content-type", "application/json")
            .body(Body::from(json!({"contents":[{"role":"user","parts":[{"text":"hi"}]}]}).to_string()))
            .expect("Gemini request"),
    ).await.expect("Gemini route");
    assert_eq!(response.status().as_u16(), 429);
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.expect("error body");
    let body = String::from_utf8(bytes.to_vec()).expect("UTF-8");
    assert!(!body.contains("\n\n"), "precommit error must not be SSE: {body:?}");
    let envelope: Value = serde_json::from_str(&body).expect("Google error envelope");
    assert_eq!(envelope["error"]["code"], 429);
}

// go: internal/handlers/chat/forward_token_test.go::TestForwardRequest_SingleTokenFieldOnWire
#[tokio::test]
async fn a_custom_chat_node_never_receives_both_token_budget_fields() {
    type Row<'a> = (&'a str, &'a str, Value, Option<(&'a str, i64)>, &'a [&'a str]);
    let rows: [Row; 5] = [
        (
            // Busbar renames it for gpt-5 and newer, which reject `max_tokens`; Go passed it on.
            "client sent max_tokens only",
            "/chat/completions",
            json!({"max_tokens":4096}),
            Some(("max_completion_tokens", 4096)),
            &["max_tokens"],
        ),
        (
            "client sent max_completion_tokens only",
            "/chat/completions",
            json!({"max_completion_tokens":8192}),
            Some(("max_completion_tokens", 8192)),
            &["max_tokens"],
        ),
        (
            "client sent both, max_completion_tokens wins",
            "/chat/completions",
            json!({"max_tokens":1024,"max_completion_tokens":2048}),
            Some(("max_completion_tokens", 2048)),
            &["max_tokens"],
        ),
        ("client sent neither", "/chat/completions", json!({}), None, &["max_tokens", "max_completion_tokens"]),
        (
            "responses client on a chat-speaking node, client sent both",
            "/responses",
            json!({"max_tokens":1024,"max_completion_tokens":2048}),
            Some(("max_completion_tokens", 2048)),
            &["max_tokens"],
        ),
    ];
    for (name, path, extra, want, absent) in rows {
        let upstream = spawn_mock(|_, _| sse_reply(200, "data: {\"id\":\"c\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n")).await;
        let f = fixture();
        let provider = "openai-compatible-chat-c04-tokens";
        f.repo.create_provider_node(
            provider,
            Some("openai-compatible"),
            Some("C04 tokens"),
            json!({"prefix":"c04tok","apiType":"chat","baseUrl":upstream.url}).as_object().expect("node data"),
        ).expect("create node");
        f.insert_conn(provider, "conn-c04-tokens", 1, &json!({"apiKey":"sk-tok","baseUrl":upstream.url,"allowPrivateNetworking":true}).to_string());
        let mut request = if path == "/responses" {
            json!({"model":"c04tok/gpt-6-luna","stream":true,"input":"hi"})
        } else {
            json!({"model":"c04tok/gpt-6-luna","stream":true,"messages":[{"role":"user","content":"hi"}]})
        };
        request.as_object_mut().expect("request").extend(extra.as_object().expect("extra").clone());
        let (status, _, body) = call(&f.app(), path, &request).await;
        assert_eq!(status.as_u16(), 200, "{name}: {body}");
        let wire = upstream.bodies.lock()[0].clone();
        if let Some((field, value)) = want {
            assert_eq!(wire[field], value, "{name}: {wire}");
        }
        for field in absent {
            assert!(wire.get(*field).is_none(), "{name}: wire body must not carry {field}: {wire}");
        }
    }
}
