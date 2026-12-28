use super::protobuf::{pb_len_field, pb_str_field, pb_varint_field, wrap_frame};
use super::*;
use crate::providers::test_support::{MockReq, MockResp, header, spawn_mock};
use crate::types::ExecBody;
use futures::StreamExt;
use serde_json::{Value, json};

const MACHINE_ID: &str = "123e4567-e89b-12d3-a456-426614174000";

fn text_frame(text: &str) -> Vec<u8> {
    wrap_frame(&pb_len_field(2, &pb_str_field(1, text)))
}

fn tool_call_frame(id: &str, name: &str, args: &str) -> Vec<u8> {
    let mcp = pb_len_field(1, &pb_str_field(1, name));
    let mut call = pb_str_field(3, &format!("{id}\nmc_x"));
    call.extend(pb_str_field(9, name));
    call.extend(pb_varint_field(11, 1));
    call.extend(pb_len_field(27, &mcp));
    call.extend(pb_str_field(10, args));
    wrap_frame(&pb_len_field(1, &call))
}

/// An image part keeps the request on the ChatService lane: text-only turns go to AgentService.
fn chat_body(model: &str, stream: bool) -> Value {
    json!({
        "model": model,
        "stream": stream,
        "messages": [{"role": "user", "content": [
            {"type": "text", "text": "hello cursor"},
            {"type": "image_url", "image_url": {"url": "https://example.com/x.png"}},
        ]}],
    })
}

fn lane_request(base: &str, body: Value, stream: bool, token: &str, conn: Value) -> ExecRequest {
    let mut conn_data = conn.as_object().cloned().unwrap_or_default();
    conn_data.insert("baseUrl".into(), json!(base));
    conn_data.insert("allowPrivateNetworking".into(), json!(true));
    ExecRequest {
        stream_recovery_enabled: false,
        stream_length_continuation_enabled: false,
        provider: "cursor".into(),
        model: "gpt-5.2".into(),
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
        conn_data,
        proxy_url: None,
        started: std::time::Instant::now(),
    }
}

fn machine() -> Value {
    json!({"machineId": MACHINE_ID})
}

async fn body_text(body: ExecBody) -> String {
    match body {
        ExecBody::Buffered(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        ExecBody::Stream(mut stream) => {
            let mut out = String::new();
            while let Some(chunk) = stream.next().await {
                out.push_str(&String::from_utf8_lossy(&chunk.expect("stream chunk")));
            }
            out
        }
    }
}

// go: internal/proxy/executor/cursor_lane_test.go::TestForwardCursor_ChatLaneStream
#[tokio::test]
async fn go_forward_cursor_chat_lane_stream() {
    let base = spawn_mock(|req: MockReq| {
        assert_eq!(
            req.path,
            "/aiserver.v1.ChatService/StreamUnifiedChatWithTools"
        );
        assert!(
            !header(&req.headers, "x-cursor-checksum").is_empty(),
            "missing x-cursor-checksum"
        );
        assert_eq!(
            header(&req.headers, "content-type"),
            "application/connect+proto"
        );
        assert!(header(&req.headers, "authorization").starts_with("Bea"));
        assert!(
            req.body.len() >= 5 && req.body[0] == 0,
            "request body is not a Connect frame"
        );
        assert!(
            req.body.windows(12).any(|window| window == b"hello cursor"),
            "request frame is missing the message text"
        );
        let mut body = text_frame("Hello");
        body.extend(tool_call_frame("call_9", "get_weather", r#"{"city":"SF"}"#));
        MockResp::bytes(200, "application/connect+proto", body)
    })
    .await;
    let response = CursorExecutor
        .execute(lane_request(
            &base,
            chat_body("gpt-5.2", true),
            true,
            "cursor_token_abc",
            machine(),
        ))
        .await
        .expect("ForwardCursor");
    let out = body_text(response.body).await;
    for want in [
        r#""role":"assistant""#,
        r#""content":"Hello""#,
        r#""name":"get_weather""#,
        r#""arguments":"{\"city\":\"SF\"}""#,
        r#""finish_reason":"tool_calls""#,
        r#""estimated":true"#,
        "data: [DONE]",
    ] {
        assert!(out.contains(want), "missing {want:?} in stream:\n{out}");
    }
    let frames = out
        .split("\n\n")
        .filter(|frame| frame.trim().starts_with("data: "))
        .count();
    assert!(
        frames >= 4,
        "frames = {frames}, want role/content/tool/finish/done"
    );
}

// go: internal/proxy/executor/cursor_lane_test.go::TestForwardCursor_ChatLaneNonStream
#[tokio::test]
async fn go_forward_cursor_chat_lane_non_stream() {
    let base = spawn_mock(|_| {
        let mut body = text_frame("Hello");
        body.extend(text_frame(" world"));
        MockResp::bytes(200, "application/connect+proto", body)
    })
    .await;
    let response = CursorExecutor
        .execute(lane_request(
            &base,
            chat_body("claude-4.5-sonnet", false),
            false,
            "cursor_token_abc",
            machine(),
        ))
        .await
        .expect("ForwardCursor");
    let out: Value =
        serde_json::from_str(&body_text(response.body).await).expect("response is JSON");
    assert_eq!(out["object"], "chat.completion");
    assert_eq!(out["choices"].as_array().unwrap().len(), 1);
    assert_eq!(out["choices"][0]["message"]["content"], "Hello world");
    assert_eq!(out["choices"][0]["finish_reason"], "stop");
    assert_eq!(out["usage"]["estimated"], true);
}

// go: internal/proxy/executor/cursor_lane_test.go::TestForwardCursor_ChatLaneErrorFrame
#[tokio::test]
async fn go_forward_cursor_chat_lane_error_frame() {
    let base = spawn_mock(|_| {
        let doc = br#"{"error":{"code":"resource_exhausted","message":"rate limited"}}"#;
        MockResp::bytes(200, "application/connect+proto", wrap_frame(doc))
    })
    .await;
    match CursorExecutor
        .execute(lane_request(
            &base,
            chat_body("gpt-5.2", false),
            false,
            "cursor_token_abc",
            machine(),
        ))
        .await
    {
        Err(Error::Upstream { status, body }) => {
            assert_eq!(status, 429);
            assert!(body.contains("rate limited"), "body = {body}");
        }
        other => panic!("want an upstream error, got {:?}", other.map(|r| r.status)),
    }
}

// go: internal/proxy/executor/cursor_lane_test.go::TestForwardCursor_RefusesEncryptedToken
#[tokio::test]
async fn go_forward_cursor_refuses_encrypted_token() {
    let request = lane_request(
        "http://127.0.0.1:1",
        chat_body("gpt-5.2", true),
        true,
        "cursor-safe-storage:v1:djEwabc",
        machine(),
    );
    match CursorExecutor.execute(request).await {
        Err(Error::BadRequest(message)) => {
            assert!(message.contains("encrypted"), "message = {message}")
        }
        other => panic!("want a 400 refusal, got {:?}", other.map(|r| r.status)),
    }
}

// go: internal/proxy/executor/cursor_lane_test.go::TestForwardCursor_ExpiredSessionFailsClosed
#[tokio::test]
async fn go_forward_cursor_expired_session_fails_closed() {
    let token = "eyJhbGciOiJIUzI1NiJ9.eyJleHAiOjE3MDAwMDAwMDB9.sig";
    let conn = json!({
        "machineId": MACHINE_ID,
        "refreshToken": "session_rt_refresh",
        "dpopJwk": {"kty": "EC", "crv": "P-256", "x": "AAAA", "y": "AAAA", "d": "AAAA"},
    });
    let request = lane_request(
        "http://127.0.0.1:1",
        chat_body("gpt-5.2", true),
        true,
        token,
        conn,
    );
    // exp is 2023-11-14: long past the refresh lead window on the real clock.
    assert!(matches!(
        CursorExecutor.execute(request).await,
        Err(Error::Unauthorized(_))
    ));
}

// go: internal/proxy/executor/cursor_lane_test.go::TestForwardCursor_FailOpenWithoutMachineID
#[tokio::test]
async fn go_forward_cursor_fail_open_without_machine_id() {
    let seen = std::sync::Arc::new(parking_lot::Mutex::new((String::new(), String::new())));
    let log = seen.clone();
    let base = spawn_mock(move |req: MockReq| {
        *log.lock() = (req.path.clone(), header(&req.headers, "authorization"));
        MockResp::json(200, r#"{"id":"x","object":"chat.completion","choices":[{"index":0,"message":{"role":"assistant","content":"stub"},"finish_reason":"stop"}]}"#)
    })
    .await;
    let mut request = lane_request(
        &base,
        chat_body("gpt-5.2", false),
        false,
        "cursor_token_abc",
        json!({}),
    );
    request.conn_data.remove("baseUrl");
    request.upstream.auth_header = Some("Authorization".into());
    let response = CursorExecutor
        .execute(request)
        .await
        .expect("fail-open forward");
    let (path, auth) = seen.lock().clone();
    assert!(
        !path.is_empty(),
        "fallback request never reached the stub upstream"
    );
    assert!(
        !auth.is_empty(),
        "fallback request carried no authorization header"
    );
    assert!(body_text(response.body).await.contains("stub"));
}

// go: internal/proxy/executor/cursor_lane_test.go::TestForwardCursor_RegistryRegistration
#[tokio::test]
async fn go_forward_cursor_registry_registration() {
    // The registry hands out the Cursor lane, not the generic forward: only the lane refuses an
    // empty access token itself instead of dialing upstream.
    let executor = crate::executor_for("cursor");
    let request = lane_request(
        "http://127.0.0.1:1",
        chat_body("gpt-5.2", false),
        false,
        "",
        machine(),
    );
    match executor.execute(request).await {
        Err(Error::Unauthorized(message)) => assert!(message.contains("Cursor"), "{message}"),
        other => panic!(
            "cursor is not registered to its lane: {:?}",
            other.map(|r| r.status)
        ),
    }
}

// ─── AgentService lane: a duplex Connect stream against a loopback upstream ─────────────────────

/// What a fake AgentService upstream sees: the request path, the Connect frames the client writes
/// (the duplex direction) and a sink for the frames it answers with. Dropping it ends the response.
struct Duplex {
    path: String,
    client: tokio::sync::mpsc::UnboundedReceiver<(u8, Vec<u8>)>,
    server: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
}

impl Duplex {
    /// The next Connect frame off the client's request body (Go `cursorReadConnectFrame`).
    async fn frame(&mut self) -> (u8, Vec<u8>) {
        tokio::time::timeout(std::time::Duration::from_secs(5), self.client.recv())
            .await
            .expect("client frame in time")
            .expect("client frame")
    }

    fn write(&self, bytes: Vec<u8>) {
        let _ = self.server.send(bytes);
    }
}

type Failures = std::sync::Arc<parking_lot::Mutex<Vec<String>>>;

/// Serves every request through `script`, which reads client frames and writes server frames
/// concurrently. A panicking script lands in the returned failure list instead of vanishing.
async fn spawn_duplex<F, Fut>(script: F) -> (String, Failures)
where
    F: Fn(Duplex) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    let script = std::sync::Arc::new(script);
    let failures = Failures::default();
    let recorded = failures.clone();
    let app = axum::Router::new().fallback(move |request: axum::extract::Request| {
        let script = script.clone();
        let failures = recorded.clone();
        async move {
            let path = request.uri().path().to_owned();
            let mut body = request.into_body().into_data_stream();
            let (client_tx, client) = tokio::sync::mpsc::unbounded_channel();
            tokio::spawn(async move {
                let mut buffer = Vec::<u8>::new();
                while let Some(Ok(chunk)) = body.next().await {
                    buffer.extend_from_slice(&chunk);
                    while buffer.len() >= 5 {
                        let length = u32::from_be_bytes([buffer[1], buffer[2], buffer[3], buffer[4]]) as usize;
                        if buffer.len() < 5 + length {
                            break;
                        }
                        let frame = (buffer[0], buffer[5..5 + length].to_vec());
                        buffer.drain(..5 + length);
                        if client_tx.send(frame).is_err() {
                            return;
                        }
                    }
                }
            });
            let (server, server_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
            let turn = script(Duplex { path, client, server });
            tokio::spawn(async move {
                if let Err(error) = tokio::spawn(turn).await {
                    failures.lock().push(error.to_string());
                }
            });
            let stream = futures::stream::unfold(server_rx, |mut receiver| async move {
                receiver
                    .recv()
                    .await
                    .map(|bytes| (Ok::<_, std::io::Error>(bytes::Bytes::from(bytes)), receiver))
            });
            http::Response::builder()
                .status(200)
                .header("content-type", "application/connect+proto")
                .body(axum::body::Body::from_stream(stream))
                .unwrap()
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{address}"), failures)
}

fn agent_text_frame(text: &str) -> Vec<u8> {
    let update = pb_len_field(1, &pb_str_field(1, text));
    wrap_frame(&pb_len_field(1, &update))
}

fn agent_thinking_frame(text: &str) -> Vec<u8> {
    let update = pb_len_field(4, &pb_str_field(1, text));
    wrap_frame(&pb_len_field(1, &update))
}

fn agent_kv_get_frame(id: u64) -> Vec<u8> {
    let mut kv = pb_varint_field(1, id);
    kv.extend(pb_len_field(2, &[]));
    wrap_frame(&pb_len_field(4, &kv))
}

fn agent_exec_context_frame() -> Vec<u8> {
    wrap_frame(&pb_len_field(2, &pb_len_field(10, &[])))
}

fn agent_mcp_call_frame(call_id: &str, name: &str) -> Vec<u8> {
    let mut entry = pb_str_field(1, "city");
    entry.extend(pb_len_field(2, &super::protobuf::agent_json_value(&json!("SF"))));
    let mut mcp = pb_str_field(1, name);
    mcp.extend(pb_len_field(2, &entry));
    mcp.extend(pb_str_field(3, call_id));
    mcp.extend(pb_str_field(5, name));
    wrap_frame(&pb_len_field(2, &pb_len_field(11, &mcp)))
}

fn contains(frame: &[u8], needle: &str) -> bool {
    frame.windows(needle.len()).any(|window| window == needle.as_bytes())
}

/// `history` alternating turns plus the final user question.
fn agent_body(history: usize) -> Value {
    let mut messages = (0..history)
        .map(|index| json!({"role": if index % 2 == 1 { "assistant" } else { "user" }, "content": "turn"}))
        .collect::<Vec<_>>();
    messages.push(json!({"role": "user", "content": "final question"}));
    json!({"model": "grok-4.6", "stream": true, "messages": messages})
}

fn agent_request(base: &str, body: Value, stream: bool) -> ExecRequest {
    lane_request(base, body, stream, "cursor_token_abc", machine())
}

// go: internal/proxy/executor/cursor_agent_test.go::TestForwardCursor_AgentLaneDuplex
#[tokio::test]
async fn go_forward_cursor_agent_lane_duplex() {
    let (base, failures) = spawn_duplex(|mut io| async move {
        assert_eq!(io.path, "/agent.v1.AgentService/Run", "want the AgentService Run path");
        let (flags, run_frame) = io.frame().await;
        assert_eq!(flags, 0, "run frame flags");
        assert!(contains(&run_frame, "grok-4.6"), "run frame is missing the model");
        assert!(contains(&run_frame, "final question"), "run frame is missing the current user message");
        io.write(agent_text_frame("Hel"));
        // KvServerMessage get: the lane must ack so the stream proceeds.
        io.write(agent_kv_get_frame(7));
        let (ack_flags, ack) = io.frame().await;
        assert_eq!(ack_flags, 0, "kv ack flags");
        assert!(!ack.is_empty(), "kv ack frame is empty");
        // ExecServerMessage request_context: acked with an empty success.
        io.write(agent_exec_context_frame());
        let (_, exec_ack) = io.frame().await;
        assert!(!exec_ack.is_empty(), "exec ack frame is empty");
        io.write(agent_text_frame("lo"));
    })
    .await;
    let response = CursorExecutor
        .execute(agent_request(&base, agent_body(3), true))
        .await
        .expect("ForwardCursor");
    let got = body_text(response.body).await;
    for want in [
        r#""content":"Hel""#,
        r#""content":"lo""#,
        r#""finish_reason":"stop""#,
        r#""estimated":true"#,
        "data: [DONE]",
    ] {
        assert!(got.contains(want), "missing {want:?} in stream:\n{got}");
    }
    assert!(failures.lock().is_empty(), "upstream script failed: {:?}", failures.lock());
}

// go: internal/proxy/executor/cursor_agent_test.go::TestForwardCursor_AgentLaneToolCall
#[tokio::test]
async fn go_forward_cursor_agent_lane_tool_call() {
    let (base, failures) = spawn_duplex(|mut io| async move {
        io.frame().await;
        io.write(agent_mcp_call_frame("call_77", "get_weather"));
    })
    .await;
    let response = CursorExecutor
        .execute(agent_request(&base, agent_body(3), true))
        .await
        .expect("ForwardCursor");
    let got = body_text(response.body).await;
    for want in [
        r#""id":"call_77""#,
        r#""name":"get_weather""#,
        r#""finish_reason":"tool_calls""#,
        "data: [DONE]",
    ] {
        assert!(got.contains(want), "missing {want:?} in stream:\n{got}");
    }
    assert!(failures.lock().is_empty(), "upstream script failed: {:?}", failures.lock());
}

// go: internal/proxy/executor/cursor_agent_test.go::TestForwardCursor_AgentLaneTrailerAuth
#[tokio::test]
async fn go_forward_cursor_agent_lane_trailer_auth() {
    use base64::Engine as _;
    let fixture: Value = serde_json::from_str(include_str!("fixtures.json")).expect("fixture JSON");
    let trailer = base64::engine::general_purpose::STANDARD
        .decode(fixture["trailerAuth"].as_str().expect("trailerAuth"))
        .expect("base64 fixture");
    // The fixture is an envelope frame; the trailer flag replaces its flag byte.
    let mut framed = vec![2u8];
    framed.extend_from_slice(&trailer[1..]);
    let (base, failures) = spawn_duplex(move |mut io| {
        let framed = framed.clone();
        async move {
            io.frame().await;
            io.write(framed);
        }
    })
    .await;
    match CursorExecutor
        .execute(agent_request(&base, agent_body(3), false))
        .await
    {
        Err(Error::Upstream { status, body }) => {
            assert_eq!(status, 401);
            assert!(body.contains("ERROR_NOT_LOGGED_IN"), "body = {body}, want the trailer message");
        }
        other => panic!("want an upstream error, got {:?}", other.map(|r| r.status)),
    }
    assert!(failures.lock().is_empty(), "upstream script failed: {:?}", failures.lock());
}

// go: internal/proxy/executor/cursor_agent_test.go::TestForwardCursor_AgentLaneEmptyTurnRetry
#[tokio::test]
async fn go_forward_cursor_agent_lane_empty_turn_retry() {
    let frames = std::sync::Arc::new(parking_lot::Mutex::new(Vec::<Vec<u8>>::new()));
    let seen = frames.clone();
    let (base, failures) = spawn_duplex(move |mut io| {
        let seen = seen.clone();
        async move {
            let (_, frame) = io.frame().await;
            let requests = {
                let mut seen = seen.lock();
                seen.push(frame);
                seen.len()
            };
            if requests == 1 {
                // Empty turn: HTTP 200, zero deltas.
                return;
            }
            io.write(agent_text_frame("recovered"));
        }
    })
    .await;
    let response = CursorExecutor
        .execute(agent_request(&base, agent_body(90), true))
        .await
        .expect("ForwardCursor");
    let got = body_text(response.body).await;
    let frames = frames.lock();
    assert_eq!(frames.len(), 2, "want the initial turn plus one retry");
    assert!(!contains(&frames[0], "[busbar]"), "the first frame must carry the full history");
    assert!(contains(&frames[1], "[busbar]"), "the retry frame must carry the tail-only note");
    assert!(got.contains("recovered"), "stream = {got}, want the recovered answer");
    assert!(failures.lock().is_empty(), "upstream script failed: {:?}", failures.lock());
}

// go: internal/proxy/executor/cursor_agent_test.go::TestForwardCursor_AgentLaneNonStream
#[tokio::test]
async fn go_forward_cursor_agent_lane_non_stream() {
    let (base, failures) = spawn_duplex(|mut io| async move {
        io.frame().await;
        io.write(agent_thinking_frame("private reasoning"));
        io.write(agent_text_frame("visible answer"));
    })
    .await;
    let response = CursorExecutor
        .execute(agent_request(&base, agent_body(3), false))
        .await
        .expect("ForwardCursor");
    let out: Value = serde_json::from_str(&body_text(response.body).await).expect("response is JSON");
    let message = &out["choices"][0]["message"];
    assert_eq!(message["content"], "visible answer");
    assert_eq!(message["reasoning_content"], "private reasoning");
    assert!(failures.lock().is_empty(), "upstream script failed: {:?}", failures.lock());
}

// A "default" model id is resolved from the live GetUsableModels catalog before the run frame.
// go: internal/proxy/executor/cursor_agent_test.go::TestForwardCursor_AutoModelResolvesFromCatalog
#[tokio::test]
async fn go_forward_cursor_auto_model_resolves_from_catalog() {
    let run_frame = std::sync::Arc::new(parking_lot::Mutex::new(Vec::<u8>::new()));
    let seen = run_frame.clone();
    let (base, failures) = spawn_duplex(move |mut io| {
        let seen = seen.clone();
        async move {
            match io.path.as_str() {
                "/agent.v1.AgentService/GetUsableModels" => {
                    // ModelDetails: field 1 {1: id, 4: name}; AvailableModels: field 2 {1: name, 5: supportsAgent}.
                    let mut detail = pb_str_field(1, "claude-4.5-sonnet");
                    detail.extend(pb_str_field(4, "Claude 4.5 Sonnet"));
                    let mut available = pb_str_field(1, "claude-4.5-sonnet");
                    available.extend(pb_varint_field(5, 1));
                    let mut body = pb_len_field(1, &detail);
                    body.extend(pb_len_field(2, &available));
                    io.write(body);
                }
                "/agent.v1.AgentService/Run" => {
                    let (_, frame) = io.frame().await;
                    *seen.lock() = frame;
                    io.write(agent_text_frame("picked"));
                }
                other => panic!("unexpected path {other:?}"),
            }
        }
    })
    .await;
    let body = json!({"model": "default", "stream": true, "messages": [{"role": "user", "content": "hi"}]});
    let response = CursorExecutor.execute(agent_request(&base, body, true)).await.expect("ForwardCursor");
    let got = body_text(response.body).await;
    assert!(contains(&run_frame.lock(), "claude-4.5-sonnet"), "run frame = {:?}, want the catalog-resolved model", String::from_utf8_lossy(&run_frame.lock()));
    assert!(got.contains("picked"), "stream = {got}");
    assert!(failures.lock().is_empty(), "upstream script failed: {:?}", failures.lock());
}

// Go `writeCompletion`: a Composer turn answers after the closing think tag inside its thinking.
#[test]
fn composer_completion_takes_its_answer_from_the_thinking() {
    let thinking = "plan it<\u{200b}/think> the answer";
    let composer = super::lane::completion("composer-1", "", thinking, Vec::new(), 4);
    assert_eq!(composer["choices"][0]["message"]["content"], "the answer");
    let other = super::lane::completion("gpt-5", "", thinking, Vec::new(), 4);
    assert!(other["choices"][0]["message"]["content"].is_null());
}
