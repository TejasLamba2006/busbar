//! Shared harness for the DeepSeek Web Go-port tests: a chat.deepseek.com stand-in serving the
//! four-call turn sequence on one loopback server, and a request builder pointed at it.
//!
//! The session store, access-token cache, retired-session queue and per-account gate are process
//! statics, as they are in the Go package, whose tests run one at a time. The harness holds one
//! process-wide lock for the lifetime of a fake upstream so those tests also run one at a time.

use super::stealth::{self, COMPLETION_PATH};
use super::*;
use crate::Upstream;
use crate::providers::test_support::{MockReq, MockResp, spawn_mock};
use http::HeaderMap;
use busbar_core::ClientFormat;
use busbar_providers::registry::ProviderFormat;
use serde_json::json;
use std::collections::HashMap;
use std::sync::LazyLock;
use tokio::sync::{Mutex as AsyncMutex, MutexGuard};

static SERIAL: AsyncMutex<()> = AsyncMutex::const_new(());

pub(super) const CHALLENGE_SALT: &str = "salt-for-test";
pub(super) const CHALLENGE_EXPIRE: i64 = 1778891543095;

#[derive(Default)]
pub(super) struct FakeState {
    pub calls: Vec<String>,
    pub headers: HashMap<String, HeaderMap>,
    pub bodies: HashMap<String, Vec<u8>>,
    pub completion_body: String,
    pub token_status: u16,
    pub token_code: i64,
    pub mute_body: String,
    pub created_sessions: usize,
    pub fail_completions: usize,
    pub fail_status: u16,
}

pub(super) struct Fake {
    pub base: String,
    pub state: Arc<Mutex<FakeState>>,
    _serial: MutexGuard<'static, ()>,
}

/// Both attestation hosts answer from one stub on a thread of its own, so a turn driven in a unit
/// test never fetches an attestation value from the internet and the stub outlives any one test's
/// runtime.
fn stub_attestation() {
    static STUB: LazyLock<()> = LazyLock::new(|| {
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("attestation stub runtime");
            runtime.block_on(async move {
                let base = spawn_mock(|req: MockReq| {
                    let value = if req.path.ends_with("/dliq") {
                        "attestation-dliq-value"
                    } else {
                        "attestation-leim-value"
                    };
                    MockResp::json(
                        200,
                        &json!({"code":0,"data":{"biz_data":{"value":value}}}).to_string(),
                    )
                    .with("x-hif-ttl", "600")
                })
                .await;
                sender.send(base).expect("attestation stub url");
                std::future::pending::<()>().await;
            });
        });
        let base = receiver.recv().expect("attestation stub url");
        *stealth::HIF_LEIM_OVERRIDE.write() = format!("{base}/leim");
        *stealth::HIF_DLIQ_OVERRIDE.write() = format!("{base}/dliq");
    });
    LazyLock::force(&STUB);
}

impl Fake {
    pub async fn new(frames: &[&str]) -> Self {
        let serial = SERIAL.lock().await;
        stub_attestation();
        // Retired sessions of an earlier test are never flushed into this test's upstream, and
        // the session store starts empty.
        client::DELETES.reset();
        SESSIONS.reset();
        stealth::HIF.clear();
        let state = Arc::new(Mutex::new(FakeState {
            completion_body: frames.concat(),
            token_status: 200,
            ..FakeState::default()
        }));
        let handler_state = state.clone();
        let base = spawn_mock(move |req: MockReq| handle(&handler_state, req)).await;
        Self {
            base,
            state,
            _serial: serial,
        }
    }

    pub fn count(&self, path: &str) -> usize {
        self.state
            .lock()
            .calls
            .iter()
            .filter(|call| *call == path)
            .count()
    }

    pub fn calls(&self) -> Vec<String> {
        self.state.lock().calls.clone()
    }

    pub fn created(&self) -> usize {
        self.state.lock().created_sessions
    }

    /// The last request body the upstream received on `path`.
    pub fn body(&self, path: &str) -> Value {
        let raw = self
            .state
            .lock()
            .bodies
            .get(path)
            .cloned()
            .unwrap_or_default();
        serde_json::from_slice(&raw)
            .unwrap_or_else(|error| panic!("decode {path} request body {raw:?}: {error}"))
    }

    pub fn header(&self, path: &str, name: &str) -> String {
        self.state
            .lock()
            .headers
            .get(path)
            .and_then(|headers| headers.get(name))
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned()
    }

    pub fn fail_next_completions(&self, count: usize, status: u16) {
        let mut state = self.state.lock();
        state.fail_completions = count;
        state.fail_status = status;
    }

    pub fn set_mute_body(&self, body: String) {
        self.state.lock().mute_body = body;
    }

    pub fn set_token_code(&self, code: i64) {
        self.state.lock().token_code = code;
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        client::DELETES.reset();
        SESSIONS.reset();
    }
}

fn handle(state: &Arc<Mutex<FakeState>>, req: MockReq) -> MockResp {
    let mut state = state.lock();
    state.calls.push(req.path.clone());
    state.headers.insert(req.path.clone(), req.headers.clone());
    state.bodies.insert(req.path.clone(), req.body.to_vec());
    match req.path.as_str() {
        "/api/v0/users/current" => MockResp::json(
            state.token_status,
            &json!({
                "code": state.token_code,
                "msg": "token rejected",
                "data": {"biz_data": {"token": "access-token-1"}},
            })
            .to_string(),
        ),
        "/api/v0/chat_session/create" => {
            state.created_sessions += 1;
            let id = format!("session-{}", state.created_sessions);
            MockResp::json(
                200,
                &json!({"code":0,"data":{"biz_data":{"chat_session":{"id":id}}}}).to_string(),
            )
        }
        "/api/v0/chat_session/delete" => MockResp::json(200, r#"{"code":0}"#),
        "/api/v0/chat/create_pow_challenge" => {
            let prefix = format!("{CHALLENGE_SALT}_{CHALLENGE_EXPIRE}_");
            let challenge = hex::encode(pow::hash_v1(format!("{prefix}0").as_bytes()));
            MockResp::json(
                200,
                &json!({"code":0,"data":{"biz_data":{"challenge":{
                    "algorithm": stealth::POW_ALGORITHM,
                    "challenge": challenge,
                    "salt": CHALLENGE_SALT,
                    "difficulty": 2,
                    "expire_at": CHALLENGE_EXPIRE,
                    "signature": "sig-1",
                    "target_path": COMPLETION_PATH,
                }}}})
                .to_string(),
            )
        }
        COMPLETION_PATH => {
            if state.fail_completions > 0 {
                state.fail_completions -= 1;
                let status = if state.fail_status == 0 {
                    500
                } else {
                    state.fail_status
                };
                return MockResp::json(status, r#"{"code":1,"msg":"chat session is gone"}"#);
            }
            if !state.mute_body.is_empty() {
                // The account-level enforcement: HTTP 200, a JSON document, and no event stream.
                return MockResp::json(200, &state.mute_body);
            }
            MockResp::sse(&state.completion_body)
        }
        _ => MockResp::json(404, "{}"),
    }
}

/// What a turn reported, whether it came back as an executor error or as a status response.
pub(super) struct Reply {
    pub status: u16,
    pub headers: HeaderMap,
    pub body: String,
    pub is_err: bool,
}

pub(super) async fn text_of(body: ExecBody) -> String {
    match body {
        ExecBody::Buffered(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        ExecBody::Stream(mut stream) => {
            let mut out = String::new();
            while let Some(chunk) = stream.next().await {
                match chunk {
                    Ok(bytes) => out.push_str(&String::from_utf8_lossy(&bytes)),
                    Err(error) => out.push_str(&format!("[stream error: {error}]")),
                }
            }
            out
        }
    }
}

pub(super) async fn run(request: ExecRequest) -> Reply {
    match DeepseekWebExecutor.execute(request).await {
        Ok(response) => Reply {
            status: response.status,
            headers: response.headers,
            body: text_of(response.body).await,
            is_err: response.status >= 400,
        },
        Err(Error::Upstream { status, body }) => Reply {
            status,
            headers: HeaderMap::new(),
            body,
            is_err: true,
        },
        Err(other) => Reply {
            status: other.status().as_u16(),
            headers: HeaderMap::new(),
            body: other.to_string(),
            is_err: true,
        },
    }
}

/// A request aimed at the fake upstream, naming the client conversation the turn belongs to.
pub(super) fn turn(fake: &Fake, token: &str, conversation: &str, body: Value) -> ExecRequest {
    ExecRequest {
        stream_recovery_enabled: false,
        stream_length_continuation_enabled: false,
        provider: "deepseek-web".into(),
        model: "deepseek-chat".into(),
        upstream: Upstream {
            url: format!("{}{COMPLETION_PATH}", fake.base),
            format: ProviderFormat::OpenAi,
            auth_header: None,
            auth_scheme: busbar_providers::registry::AuthScheme::Bearer,
            headers: Vec::new(),
        },
        credential: token.into(),
        body,
        stream: false,
        client_format: ClientFormat::Chat,
        connection_id: "conn".into(),
        auth_type: String::new(),
        api_key_id: String::new(),
        session_id: conversation.into(),
        conn_data: serde_json::Map::from_iter([("allowPrivateNetworking".to_owned(), json!(true))]),
        proxy_url: None,
        started: std::time::Instant::now(),
    }
}

pub(super) fn with_conn(mut request: ExecRequest, key: &str, value: Value) -> ExecRequest {
    request.conn_data.insert(key.to_owned(), value);
    request
}

pub(super) fn streaming(mut request: ExecRequest) -> ExecRequest {
    request.stream = true;
    request
}

/// An OpenAI chat-completions request body.
pub(super) fn chat_body(model: &str, messages: &[Value]) -> Value {
    json!({"model": model, "messages": messages})
}

pub(super) fn user(text: &str) -> Value {
    json!({"role": "user", "content": text})
}

pub(super) fn assistant(text: &str) -> Value {
    json!({"role": "assistant", "content": text})
}

/// A completion answer carrying the upstream's own message id and a FINISHED status, which is
/// what a persisted session needs in order to be continued by the next turn.
pub(super) fn turn_frames(message_id: i64, text: &str) -> String {
    format!(
        "data: {}\n\ndata: {{\"p\":\"response/status\",\"v\":\"FINISHED\"}}\n\n",
        json!({"v":{"response":{"message_id":message_id,"fragments":[{"type":"RESPONSE","content":text}]}}})
    )
}

pub(super) fn mute_body() -> String {
    let until = chrono::Utc::now().timestamp() + 72 * 3600;
    format!(
        r#"{{"code":0,"data":{{"biz_code":5,"biz_msg":"user is muted","biz_data":{{"is_muted":1,"mute_until":{until}}}}}}}"#
    )
}

/// A declared tool with the given name and (optionally) parameters schema.
pub(super) fn tool_spec(name: &str, parameters: Option<Value>) -> tools::ToolSpec {
    tools::ToolSpec {
        name: name.to_owned(),
        description: String::new(),
        parameters,
    }
}

/// `get_weather` with a required string `city`, the binding tests' declaration.
pub(super) fn binding_tools() -> Vec<tools::ToolSpec> {
    vec![tool_spec(
        "get_weather",
        Some(json!({"type":"object","properties":{"city":{"type":"string"}},"required":["city"]})),
    )]
}

/// An upstream body that carries an answer and signs it off, so the tool path reads it as a
/// complete turn. The framing is the real one: SSE `data:` lines ended by a blank line.
pub(super) fn signed_off_turn(answer: &str) -> delivery::UpstreamChunks {
    let events = [
        json!({"v":{"response":{"fragments":[{"type":"RESPONSE","content":answer,"status":1}]}}})
            .to_string(),
        r#"{"p":"response/status","o":"SET","v":"FINISHED"}"#.to_owned(),
    ];
    let body = format!("data: {}\n\n", events.join("\n\ndata: "));
    Box::pin(futures::stream::once(async move {
        Ok::<_, String>(Bytes::from(body))
    }))
}

/// A raw upstream body, exactly as given.
pub(super) fn raw_upstream(body: &str) -> delivery::UpstreamChunks {
    let body = body.to_owned();
    Box::pin(futures::stream::once(async move {
        Ok::<_, String>(Bytes::from(body))
    }))
}

pub(super) const RATE_LIMIT_HINT_FRAME: &str = "data: {\"type\":\"error\",\"content\":\"消息发送过于频繁，请稍后重试\",\"finish_reason\":\"rate_limit_reached\"}\n\n";
pub(super) const CLIENT_REJECTED_TOAST_FRAME: &str = "data: {\"type\":\"error\",\"content\":\"update to the latest version\",\"finish_reason\":\"unsupported_client_by_model\"}\n\n";

// go: internal/proxy/executor/deepseek_web_test.go::TestForwardDeepSeekWebStreams
#[tokio::test]
async fn go_forward_deepseek_web_streams() {
    let fake = Fake::new(&[
        "data: {\"p\":\"response\",\"v\":{\"response\":{\"thinking_enabled\":true,\"fragments\":[{\"type\":\"THINK\",\"content\":\"weighing it\"}]}}}\n\n",
        "data: {\"p\":\"response\",\"v\":{\"response\":{\"fragments\":[{\"type\":\"ANSWER\",\"content\":\"the answer\"}]}}}\n\n",
        "data: {\"p\":\"response/status\",\"v\":\"FINISHED\"}\n\n",
    ])
    .await;
    let mut request = streaming(turn(
        &fake,
        "user-token-1",
        "",
        chat_body("deepseek-v4-pro-think", &[user("hello")]),
    ));
    request.model = "deepseek-v4-pro-think".into();
    stealth::TOKENS.drop_token("user-token-1");
    let reply = run(request).await;
    assert_eq!(reply.status, 200, "{}", reply.body);

    // Stealth is on by default, so a plain request with no client session id creates a session
    // and retires it when the turn ends; the retirement is queued, so the delete arrives on the
    // flush and not in the turn's own call sequence.
    let want = [
        "/api/v0/users/current",
        "/api/v0/chat_session/create",
        "/api/v0/chat/create_pow_challenge",
        COMPLETION_PATH,
    ];
    assert_eq!(fake.calls(), want);

    // The completion always asks the upstream for a stream, whatever the client asked for.
    assert_eq!(fake.body(COMPLETION_PATH)["stream"], json!(true));
    assert_eq!(
        fake.header(COMPLETION_PATH, "referer"),
        format!("{}/a/chat/s/session-1", fake.base)
    );

    client::flush_session_deletes().await;
    assert_eq!(fake.count("/api/v0/chat_session/delete"), 1);

    // The proof of work must be a real answer to this challenge, not a header that merely exists.
    let header = fake.header(COMPLETION_PATH, "x-ds-pow-response");
    assert!(
        !header.is_empty(),
        "completion carried no X-Ds-Pow-Response header"
    );
    let decoded =
        base64::Engine::decode(&base64::engine::general_purpose::STANDARD, header).unwrap();
    let answer: Value = serde_json::from_slice(&decoded).unwrap();
    let prefix = format!("{CHALLENGE_SALT}_{CHALLENGE_EXPIRE}_");
    let nonce = answer["answer"].as_i64().unwrap();
    assert_eq!(
        hex::encode(pow::hash_v1(format!("{prefix}{nonce}").as_bytes())),
        answer["challenge"].as_str().unwrap()
    );
    assert_eq!(answer["target_path"], json!(COMPLETION_PATH));

    // The set is the one a CHAT call carries: the site issues chat calls below the interceptor
    // that adds the `x-client-*` block.
    for (name, want) in [
        ("origin", fake.base.as_str()),
        ("authorization", "Bearer access-token-1"),
        ("sec-fetch-mode", "cors"),
        ("x-hif-leim", "attestation-leim-value"),
        ("x-hif-dliq", "attestation-dliq-value"),
        ("content-type", "application/json"),
        ("priority", "u=1, i"),
    ] {
        assert_eq!(
            fake.header(COMPLETION_PATH, name),
            want,
            "completion {name}"
        );
    }
    assert_eq!(
        fake.header(COMPLETION_PATH, "user-agent"),
        stealth::USER_AGENT
    );
    for name in [
        "x-client-bundle-id",
        "x-client-version",
        "x-client-platform",
        "x-client-locale",
        "sec-ch-ua",
        "sec-ch-ua-mobile",
        "sec-ch-ua-platform",
    ] {
        assert_eq!(
            fake.header(COMPLETION_PATH, name),
            "",
            "completion {name} must be absent"
        );
    }

    let body = reply.body;
    assert!(
        body.contains(r#""reasoning_content":"weighing it""#),
        "{body}"
    );
    assert!(body.contains(r#""content":"the answer""#), "{body}");
    assert!(body.contains(r#""finish_reason":"stop""#), "{body}");
    assert!(body.trim().ends_with("data: [DONE]"), "{body}");
}

// go: internal/proxy/executor/deepseek_web_test.go::TestForwardDeepSeekWebNonStream
#[tokio::test]
async fn go_forward_deepseek_web_non_stream() {
    let fake = Fake::new(&[
        "data: {\"p\":\"response/fragments\",\"v\":[{\"type\":\"THINK\",\"content\":\"considering\"}]}\n\n",
        "data: {\"p\":\"response/fragments\",\"v\":[{\"type\":\"ANSWER\",\"content\":\"42\"}]}\n\n",
        "data: {\"p\":\"response/status\",\"v\":\"FINISHED\"}\n\n",
    ])
    .await;
    let reply = run(turn(
        &fake,
        "user-token-2",
        "",
        chat_body("deepseek-chat", &[user("meaning of life?")]),
    ))
    .await;
    assert_eq!(reply.status, 200, "{}", reply.body);
    let completion: Value = serde_json::from_str(&reply.body).expect("chat.completion body");
    assert_eq!(completion["object"], json!("chat.completion"));
    let choices = completion["choices"].as_array().unwrap();
    assert_eq!(choices.len(), 1);
    assert_eq!(choices[0]["message"]["content"], json!("42"));
    assert_eq!(
        choices[0]["message"]["reasoning_content"],
        json!("considering")
    );
    // The upstream is asked for a stream even for a non-streaming client.
    assert_eq!(fake.body(COMPLETION_PATH)["stream"], json!(true));
}

// go: internal/proxy/executor/deepseek_web_test.go::TestForwardDeepSeekWebRejectsExpiredToken
#[tokio::test]
async fn go_forward_deepseek_web_rejects_expired_token() {
    // 40003 is this API's observed "Authorization Failed" code.
    let fake = Fake::new(&[]).await;
    fake.set_token_code(enforce::CODE_AUTH_FAILED);
    let reply = run(turn(
        &fake,
        "stale-token",
        "",
        chat_body("deepseek-chat", &[user("hi")]),
    ))
    .await;
    assert_eq!(
        reply.status, 401,
        "a 401 the router can rotate on: {}",
        reply.body
    );
}

// go: internal/proxy/executor/deepseek_web_test.go::TestForwardDeepSeekWebTruncatedStream
#[tokio::test]
async fn go_forward_deepseek_web_truncated_stream() {
    let fake = Fake::new(&[
        "data: {\"p\":\"response/fragments\",\"v\":[{\"type\":\"ANSWER\",\"content\":\"I'll check that\"}]}\n\n",
    ])
    .await;
    let reply = run(streaming(turn(
        &fake,
        "user-token-3",
        "",
        chat_body("deepseek-chat", &[user("hi")]),
    )))
    .await;
    assert!(
        reply.body.contains("[DONE]"),
        "an aborted stream must still terminate; body: {}",
        reply.body
    );
    assert!(
        !reply.body.contains(r#""finish_reason":"stop""#),
        "a truncated answer must not be labelled a completed turn; body: {}",
        reply.body
    );
}

// go: internal/proxy/executor/deepseek_web_test.go::TestForwardDeepSeekWebRejectsMissingCredential
#[tokio::test]
async fn go_forward_deepseek_web_rejects_missing_credential() {
    let fake = Fake::new(&[]).await;
    let reply = run(streaming(turn(
        &fake,
        "",
        "",
        chat_body("deepseek-chat", &[user("hi")]),
    )))
    .await;
    assert!(
        reply.is_err,
        "a request with no userToken must not be served"
    );
    assert!(
        fake.calls().is_empty(),
        "no upstream call without a credential, got {:?}",
        fake.calls()
    );
}
