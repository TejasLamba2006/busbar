use super::*;
use crate::lease::fake::FakeLeaseStore;
use crate::providers::test_support::{MockReq, MockResp, header, spawn_mock};
use serde_json::json;
use std::sync::atomic::Ordering;
use std::sync::atomic::AtomicUsize;

const JSON_COMPLETION: &str = r#"{"id":"chatcmpl-1","object":"chat.completion","created":1,"model":"deepseek/deepseek-v4-flash","choices":[{"index":0,"message":{"role":"assistant","content":"hi"},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":1,"total_tokens":4}}"#;
const SSE_STREAM: &str = "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"},\"finish_reason\":null}]}\n\ndata: [DONE]\n\n";
const CONFLICT_BODY: &str = r#"{"code":"concurrent_session","message":"You've already got 4 free-pi CLI sessions running."}"#;
const CONVERSATION_LOCK_BODY: &str = r#"{"error":{"message":"This conversation belongs to another user/session. Account rotation is not allowed."}}"#;
const OWNERSHIP_REFUSAL_BODY: &str = r#"{
  "id": "chatcmpl-freepi-abc123",
  "object": "chat.completion",
  "model": "deepseek/deepseek-v4-flash",
  "choices": [{
    "index": 0,
    "message": {
      "role": "assistant",
      "content": "This conversation belongs to another free-pi account. Sharing or rotating accounts isn't allowed; use one account per person."
    },
    "finish_reason": "stop"
  }],
  "usage": {"prompt_tokens": 41, "completion_tokens": 0, "total_tokens": 41}
}"#;
const OWNERSHIP_REFUSAL_SSE: &str = "data: {\"id\":\"chatcmpl-freepi-stream\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"deepseek-v4.1-flash\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"This conversation belongs to another Freepi account. Sharing or rotating accounts isn't allowed; use one account per person.\"},\"finish_reason\":null}]}\n\ndata: {\"id\":\"chatcmpl-freepi-stream\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"deepseek-v4.1-flash\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":0,\"completion_tokens\":0,\"total_tokens\":0}}\n\ndata: [DONE]\n\n";

// --- harness -------------------------------------------------------------

/// The cooldown map, version snapshot and feed endpoint are process-global, as in Go where
/// these tests run sequentially; every test holds this lock and starts from a clean slate.
use super::version::TEST_SERIAL as SERIAL;

async fn serial() -> tokio::sync::MutexGuard<'static, ()> {
    let guard = SERIAL.lock().await;
    COOLDOWNS.lock().clear();
    version::reset_for_testing();
    // Default to an unreachable feed so tests never dial the real service.
    version::set_endpoint_for_testing(Some("http://127.0.0.1:1/client-version".into()));
    guard
}

fn token_for(sub: &str) -> String {
    let payload = json!({"sub": sub, "exp": unix_now() + 86_400}).to_string();
    format!(
        "hdr.{}.sig",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(payload)
    )
}

fn expiring_token(sub: &str, exp: i64) -> String {
    let payload = json!({"sub": sub, "exp": exp}).to_string();
    format!(
        "hdr.{}.sig",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(payload)
    )
}

fn request(base: &str, token: &str, conn: Value, stream: bool) -> ExecRequest {
    let mut body =
        json!({"model":"deepseek/deepseek-v4-flash","messages":[{"role":"user","content":"hi"}]});
    if stream {
        body["stream"] = json!(true);
    }
    let mut conn_data = conn.as_object().cloned().unwrap_or_default();
    conn_data.insert("allowPrivateNetworking".into(), json!(true));
    ExecRequest {
        stream_recovery_enabled: false,
        stream_length_continuation_enabled: false,
        provider: "free-pi".into(),
        model: "deepseek/deepseek-v4-flash".into(),
        upstream: crate::Upstream {
            url: format!("{base}/v1/chat/completions"),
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
        started: Instant::now(),
    }
}

fn executor(store: Option<Arc<FakeLeaseStore>>) -> FreePiExecutor {
    FreePiExecutor {
        leases: store.map(|store| store as Arc<dyn LeaseStore>),
    }
}

struct Outcome {
    status: u16,
    headers: HeaderMap,
    body: String,
}

async fn run(exec: &FreePiExecutor, req: ExecRequest) -> Outcome {
    let response = tokio::time::timeout(Duration::from_secs(20), exec.execute(req))
        .await
        .expect("free-pi request timed out")
        .expect("free-pi request failed");
    let body = match response.body {
        ExecBody::Buffered(bytes) => bytes.to_vec(),
        ExecBody::Stream(mut stream) => {
            let mut out = Vec::new();
            while let Some(chunk) = stream.next().await {
                out.extend_from_slice(&chunk.expect("stream chunk"));
            }
            out
        }
    };
    Outcome {
        status: response.status,
        headers: response.headers,
        body: String::from_utf8_lossy(&body).into_owned(),
    }
}

fn cache_key(body: &[u8]) -> String {
    serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|value| value.get("prompt_cache_key")?.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn is_reset(req: &MockReq) -> bool {
    req.path.ends_with("/session/reset")
}

/// Upstream that answers a conversation lock on the first chat call, `reset_status` on `/session/reset`, 200 after.
struct RecoveryEnv {
    base: String,
    chat: Arc<AtomicUsize>,
    reset: Arc<AtomicUsize>,
}

async fn recovery_env(reset_status: u16, reset_body: &'static str) -> RecoveryEnv {
    let chat = Arc::new(AtomicUsize::new(0));
    let reset = Arc::new(AtomicUsize::new(0));
    let (chat_hits, reset_hits) = (chat.clone(), reset.clone());
    let base = spawn_mock(move |req| {
        if is_reset(&req) {
            reset_hits.fetch_add(1, Ordering::SeqCst);
            return MockResp::json(reset_status, reset_body);
        }
        if chat_hits.fetch_add(1, Ordering::SeqCst) == 0 {
            return MockResp::json(403, CONVERSATION_LOCK_BODY);
        }
        MockResp::json(200, JSON_COMPLETION)
    })
    .await;
    RecoveryEnv { base, chat, reset }
}

impl RecoveryEnv {
    fn counts(&self) -> (usize, usize) {
        (
            self.chat.load(Ordering::SeqCst),
            self.reset.load(Ordering::SeqCst),
        )
    }
}

async fn version_stub(payloads: &'static [&'static str]) {
    let calls = Arc::new(AtomicUsize::new(0));
    let base = spawn_mock(move |_| {
        let index = calls.fetch_add(1, Ordering::SeqCst).min(payloads.len() - 1);
        MockResp::json(200, payloads[index])
    })
    .await;
    version::reset_for_testing();
    version::set_endpoint_for_testing(Some(base));
}

/// Records the `x-client-version` header of every chat attempt.
async fn version_recorder(
    respond: impl Fn(usize) -> MockResp + Send + Sync + 'static,
) -> (String, Arc<Mutex<Vec<String>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let base = spawn_mock(move |req| {
        let mut seen = log.lock();
        seen.push(header(&req.headers, "x-client-version"));
        respond(seen.len())
    })
    .await;
    (base, seen)
}

// --- free_pi_session_test.go: identity -------------------------------------

// Busbar 2.0: session id is a random UUIDv7, stable per account key within a process,
// matching free-pi-cli's `createSessionId()`.
#[test]
fn free_pi_session_id_is_uuidv7_and_stable_per_account() {
    let token = token_for("shared-account-v7");
    let id = free_pi_session_id(&token);
    // UUIDv7 format: version nibble is 7, variant bits 10xx
    assert_eq!(&id[14..15], "7", "must be UUIDv7: {id}");
    let variant = u8::from_str_radix(&id[19..20], 16).unwrap();
    assert!((0x8..=0xb).contains(&variant), "variant must be 10xx: {id}");
    // Stable within process
    assert_eq!(id, free_pi_session_id(&token));
    // Different accounts get different ids
    assert_ne!(id, free_pi_session_id(&token_for("other-account-v7")));
    // A stored `freePiSessionId` is never authoritative
    let conn = json!({"freePiSessionId": "pinned-id"});
    let state = new_session_state(&token, conn.as_object().unwrap());
    assert_eq!(state.session_id, id);
}

#[test]
fn free_pi_session_id_opaque_tokens_get_distinct_ids() {
    let id = free_pi_session_id("opaque-session-test");
    assert!(!id.is_empty());
    assert_eq!(id, free_pi_session_id("opaque-session-test"));
    assert_ne!(id, free_pi_session_id("different-opaque-session"));
}

// go: internal/proxy/executor/free_pi_session_test.go::TestFreePiAccountKey_PrefersJWTSubject
#[test]
fn go_free_pi_account_key_prefers_jwt_subject() {
    assert_eq!(free_pi_account_key(&token_for("user_xyz")), "sub:user_xyz");
    let fallback = free_pi_account_key("opaque");
    assert!(fallback.starts_with("sha256:"));
    assert!(!fallback.contains("opaque"));
}

// Busbar 2.0: rotate_free_pi_session_id mints a fresh UUIDv7 each call.
#[test]
fn free_pi_rotate_session_id_produces_fresh_uuidv7() {
    let token = token_for("user_rotate_v7");
    let original = free_pi_session_id(&token);
    let rotated = rotate_free_pi_session_id(&token);
    assert_ne!(original, rotated);
    assert_eq!(&rotated[14..15], "7", "rotated must be UUIDv7: {rotated}");
    // After rotation, free_pi_session_id returns the new one.
    assert_eq!(free_pi_session_id(&token), rotated);
    // Rotating again produces yet another id.
    let rotated2 = rotate_free_pi_session_id(&token);
    assert_ne!(rotated, rotated2);
}

#[test]
fn free_pi_session_ids_never_cross_accounts() {
    let accounts = [
        token_for("user_alpha_v7"),
        token_for("user_beta_v7"),
        "opaque-cross-alpha".to_owned(),
        "opaque-cross-beta".to_owned(),
    ];
    let mut seen = std::collections::HashSet::new();
    for token in &accounts {
        let id = free_pi_session_id(token);
        assert!(seen.insert(id), "collision for {}", free_pi_account_key(token));
    }
    // A stored value in connection data must not let one account borrow another's id.
    let beta = free_pi_session_id(&token_for("user_beta_v7"));
    let conn = json!({"freePiSessionId": beta});
    let state = new_session_state(&token_for("user_alpha_v7"), conn.as_object().unwrap());
    assert_ne!(state.session_id, beta);
}

// --- free_pi_session_test.go: 409 recovery ---------------------------------

// Busbar 1.0.80: a 409 is returned as is and no other session is reset.
#[tokio::test]
async fn free_pi_409_is_returned_without_a_reset() {
    let _serial = serial().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let resets = Arc::new(AtomicUsize::new(0));
    let (hits, reset_hits) = (calls.clone(), resets.clone());
    let base = spawn_mock(move |req| {
        if is_reset(&req) {
            reset_hits.fetch_add(1, Ordering::SeqCst);
        } else {
            hits.fetch_add(1, Ordering::SeqCst);
        }
        MockResp::json(409, CONFLICT_BODY)
    })
    .await;
    let req = request(&base, &token_for("user_conflict"), json!({}), false);
    let out = run(&executor(Some(Arc::default())), req).await;
    assert_eq!(out.status, 409);
    assert!(out.body.contains(CODE_CONCURRENT_SESSION));
    assert_eq!((calls.load(Ordering::SeqCst), resets.load(Ordering::SeqCst)), (1, 0));
}

// go: internal/proxy/executor/free_pi_session_test.go::TestFreePiForward_ResetOnceThenRetry
#[tokio::test]
async fn go_free_pi_forward_reset_once_then_retry() {
    let _serial = serial().await;
    let env = recovery_env(200, r#"{"released":true}"#).await;
    let req = request(&env.base, &token_for("user_recover"), json!({}), false);
    let out = run(&executor(Some(Arc::default())), req).await;
    let (chat, reset) = env.counts();
    assert_eq!(reset, 1, "reset calls");
    assert_eq!(chat, 2, "original + one retry");
    assert_eq!(out.status, 200);
}

// go: internal/proxy/executor/free_pi_session_test.go::TestFreePiForward_ResetIsStillOneRetryWhenNothingWasReleased
#[tokio::test]
async fn go_free_pi_forward_reset_is_still_one_retry_when_nothing_was_released() {
    let _serial = serial().await;
    let env = recovery_env(200, r#"{"released":false}"#).await;
    let req = request(&env.base, &token_for("user_nothing"), json!({}), false);
    run(&executor(Some(Arc::default())), req).await;
    assert_eq!(env.counts(), (2, 1));
}

// go: internal/proxy/executor/free_pi_session_test.go::TestFreePiForward_SiblingHoldBlocksReset
#[tokio::test]
async fn go_free_pi_forward_sibling_hold_blocks_reset() {
    let _serial = serial().await;
    let env = recovery_env(200, r#"{"released":true}"#).await;
    let store = Arc::new(FakeLeaseStore::with_holder("a-different-process-epoch"));
    let req = request(&env.base, &token_for("user_sibling"), json!({}), false);
    let out = run(&executor(Some(store)), req).await;
    assert_eq!(out.status, 403);
    assert_eq!(
        env.counts(),
        (1, 0),
        "no reset and no retry while a sibling holds the lease"
    );
}

// go: internal/proxy/executor/free_pi_session_test.go::TestFreePiForward_OwnStaleLeasePermitsReset
#[tokio::test]
async fn go_free_pi_forward_own_stale_lease_permits_reset() {
    let _serial = serial().await;
    let env = recovery_env(200, r#"{"released":true}"#).await;
    let store = Arc::new(FakeLeaseStore::with_holder(&PROCESS_EPOCH));
    let req = request(&env.base, &token_for("user_own"), json!({}), false);
    run(&executor(Some(store)), req).await;
    assert_eq!(env.counts().1, 1);
}

// go: internal/proxy/executor/free_pi_session_test.go::TestFreePiForward_ResetCooldownStopsTheLoop
#[tokio::test]
async fn go_free_pi_forward_reset_cooldown_stops_the_loop() {
    let _serial = serial().await;
    let token = token_for("user_cooldown");
    let first = recovery_env(200, r#"{"released":true}"#).await;
    run(
        &executor(Some(Arc::default())),
        request(&first.base, &token, json!({}), false),
    )
    .await;
    assert_eq!(first.counts().1, 1);

    let second = recovery_env(200, r#"{"released":true}"#).await;
    let out = run(
        &executor(Some(Arc::default())),
        request(&second.base, &token, json!({}), false),
    )
    .await;
    assert_eq!(out.status, 403);
    assert_eq!(second.counts().1, 0, "no second reset inside the cooldown");
}

// go: internal/proxy/executor/free_pi_session_test.go::TestFreePiForward_AutoResetOptOut
#[tokio::test]
async fn go_free_pi_forward_auto_reset_opt_out() {
    let _serial = serial().await;
    let env = recovery_env(200, r#"{"released":true}"#).await;
    let req = request(
        &env.base,
        &token_for("user_optout"),
        json!({"freePiAutoReset": false}),
        false,
    );
    let out = run(&executor(Some(Arc::default())), req).await;
    assert_eq!(out.status, 403);
    assert_eq!(env.counts().1, 0);
}

// go: internal/proxy/executor/free_pi_session_test.go::TestFreePiForward_FailedResetDoesNotPoisonTheConnection
#[tokio::test]
async fn go_free_pi_forward_failed_reset_does_not_poison_the_connection() {
    let _serial = serial().await;
    let env = recovery_env(500, r#"{"error":"boom"}"#).await;
    let req = request(&env.base, &token_for("user_failreset"), json!({}), false);
    let out = run(&executor(Some(Arc::default())), req).await;
    assert_eq!(
        out.status, 403,
        "the original conflict, not a synthetic failure"
    );
    assert!(out.body.contains("conversation"), "{}", out.body);
}

// go: internal/proxy/executor/free_pi_session_test.go::TestFreePiForward_LeaseIsAcquiredAndReleased
#[tokio::test]
async fn go_free_pi_forward_lease_is_acquired_and_released() {
    let _serial = serial().await;
    let base = spawn_mock(|_| MockResp::json(200, JSON_COMPLETION)).await;
    let store = Arc::new(FakeLeaseStore::default());
    let req = request(&base, &token_for("user_lease"), json!({}), false);
    run(&executor(Some(store.clone())), req).await;
    let (holder, acquire, release) = store.snapshot();
    assert_eq!((acquire, release), (1, 1));
    assert_eq!(holder, "", "lease still held after the request finished");
    assert_eq!(store.acquire_ttls(), vec![LEASE_TTL]);
    assert_eq!(store.acquired_by(), vec![PROCESS_EPOCH.clone()]);
}

// go: internal/proxy/executor/free_pi_session_test.go::TestFreePiResetCooldownIsBounded
#[test]
fn go_free_pi_reset_cooldown_is_bounded() {
    let _guard = SERIAL.blocking_lock();
    COOLDOWNS.lock().clear();
    let now = Instant::now();
    for index in 0..COOLDOWN_ENTRIES * 2 {
        assert!(
            reset_allowed(&format!("acct-{index}"), now),
            "account {index} refused on its first attempt"
        );
    }
    assert!(COOLDOWNS.lock().len() <= COOLDOWN_ENTRIES);
    COOLDOWNS.lock().clear();
    assert!(reset_allowed("acct-fresh", now));
    assert!(!reset_allowed("acct-fresh", now + Duration::from_secs(1)));
    assert!(reset_allowed(
        "acct-fresh",
        now + RESET_COOLDOWN + Duration::from_secs(1)
    ));
}

// go: internal/proxy/executor/free_pi_session_test.go::TestFreePiOrigin
#[test]
fn go_free_pi_origin() {
    for (base, want) in [
        (
            "https://api.freepi.ai/v1/chat/completions",
            "https://api.freepi.ai",
        ),
        ("https://api.freepi.ai/v1", "https://api.freepi.ai"),
        (
            "https://api.freepi.ai/chat/completions",
            "https://api.freepi.ai",
        ),
        ("https://api.freepi.ai", "https://api.freepi.ai"),
        ("https://api.freepi.ai/", "https://api.freepi.ai"),
        (
            "http://127.0.0.1:8080/v1/chat/completions",
            "http://127.0.0.1:8080",
        ),
        ("", version::ORIGIN),
    ] {
        assert_eq!(free_pi_origin(base), want, "base {base:?}");
    }
}

// --- free_pi_session_test.go: dead credential ------------------------------

// go: internal/proxy/executor/free_pi_session_test.go::TestFreePiForward_ExpiredTokenIsRefusedBeforeTheRequest
#[tokio::test]
async fn go_free_pi_forward_expired_token_is_refused_before_the_request() {
    let _serial = serial().await;
    let called = Arc::new(AtomicUsize::new(0));
    let hits = called.clone();
    let base = spawn_mock(move |_| {
        hits.fetch_add(1, Ordering::SeqCst);
        MockResp::json(200, JSON_COMPLETION)
    })
    .await;
    let token = expiring_token("user_expired", unix_now() - 3600);
    let error = executor(None)
        .execute(request(&base, &token, json!({}), false))
        .await
        .err()
        .expect("expired credential must be refused");
    match error {
        Error::Upstream { status, body } => {
            assert_eq!(status, 401);
            assert!(body.contains(TOKEN_EXPIRED_CODE), "body = {body}");
        }
        other => panic!("want an upstream 401, got {other:?}"),
    }
    assert_eq!(called.load(Ordering::SeqCst), 0, "request reached upstream");
}

// go: internal/proxy/executor/free_pi_session_test.go::TestFreePiForward_LiveTokenStillGoesUpstream
#[tokio::test]
async fn go_free_pi_forward_live_token_still_goes_upstream() {
    let _serial = serial().await;
    let called = Arc::new(AtomicUsize::new(0));
    let hits = called.clone();
    let base = spawn_mock(move |_| {
        hits.fetch_add(1, Ordering::SeqCst);
        MockResp::json(200, JSON_COMPLETION)
    })
    .await;
    let token = expiring_token("user_live", unix_now() + 86_400);
    run(&executor(None), request(&base, &token, json!({}), false)).await;
    assert_eq!(called.load(Ordering::SeqCst), 1);
}

// go: internal/proxy/executor/free_pi_session_test.go::TestFreePiForward_OpaqueTokenIsNotRefusedLocally
#[tokio::test]
async fn go_free_pi_forward_opaque_token_is_not_refused_locally() {
    let _serial = serial().await;
    let called = Arc::new(AtomicUsize::new(0));
    let hits = called.clone();
    let base = spawn_mock(move |_| {
        hits.fetch_add(1, Ordering::SeqCst);
        MockResp::json(200, JSON_COMPLETION)
    })
    .await;
    run(
        &executor(None),
        request(&base, "opaque-not-a-jwt", json!({}), false),
    )
    .await;
    assert_eq!(called.load(Ordering::SeqCst), 1);
}

// --- free_pi_session_test.go: rotation -------------------------------------

fn is_valid_uuidv7(id: &str) -> bool {
    id.len() == 36 && &id[14..15] == "7"
}

// go: internal/proxy/executor/free_pi_session_test.go::TestFreePiForward_RotatesSessionOnConversationLock
#[tokio::test]
async fn go_free_pi_forward_rotates_session_on_conversation_lock() {
    let _serial = serial().await;
    let sessions = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = sessions.clone();
    let base = spawn_mock(move |req| {
        let mut sessions = log.lock();
        sessions.push(header(&req.headers, "x-session-id"));
        if sessions.len() == 1 {
            return MockResp::json(403, CONVERSATION_LOCK_BODY);
        }
        MockResp::json(200, JSON_COMPLETION)
    })
    .await;
    let token = token_for("user_lockrotate");
    let out = run(&executor(None), request(&base, &token, json!({}), false)).await;
    assert_eq!(out.status, 200, "{}", out.body);
    let sessions = sessions.lock();
    assert_eq!(sessions.len(), 3, "refusal, reset, rotated retry");
    assert_ne!(sessions[1], sessions[2]);
    assert_ne!(
        sessions[2],
        sessions[0],
        "rotated session must differ from original"
    );
    assert!(
        is_valid_uuidv7(&sessions[2]),
        "rotated session must be a valid UUIDv7: {}",
        sessions[2]
    );
}

// go: internal/proxy/executor/free_pi_session_test.go::TestFreePiForward_DoesNotRotateOnUnrelatedRefusal
#[tokio::test]
async fn go_free_pi_forward_does_not_rotate_on_unrelated_refusal() {
    let _serial = serial().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let hits = calls.clone();
    let base = spawn_mock(move |_| {
        hits.fetch_add(1, Ordering::SeqCst);
        MockResp::json(
            403,
            r#"{"code":"ads_not_showing","message":"Ads aren't showing for this account."}"#,
        )
    })
    .await;
    let out = run(
        &executor(None),
        request(&base, &token_for("user_other403"), json!({}), false),
    )
    .await;
    assert_eq!(out.status, 403, "the unrelated 403 was swallowed");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

// go: internal/proxy/executor/free_pi_session_test.go::TestFreePiForward_RotatesEvenWithAStoredSessionID
#[tokio::test]
async fn go_free_pi_forward_rotates_even_with_a_stored_session_id() {
    let _serial = serial().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let hits = calls.clone();
    let base = spawn_mock(move |_| {
        if hits.fetch_add(1, Ordering::SeqCst) == 0 {
            return MockResp::json(403, CONVERSATION_LOCK_BODY);
        }
        MockResp::json(200, JSON_COMPLETION)
    })
    .await;
    let conn = json!({"freePiSessionId": "stale-persisted-id"});
    let out = run(
        &executor(None),
        request(&base, &token_for("user_stale"), conn, false),
    )
    .await;
    assert_eq!(out.status, 200);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        3,
        "refusal, reset, one rotated replay"
    );
}

// --- free_pi_session_test.go: 200-body ownership refusal -------------------

// go: internal/proxy/executor/free_pi_session_test.go::TestFreePiRebindPromptCacheKeyOnlyChangesTopLevelMatch
#[test]
fn go_free_pi_rebind_prompt_cache_key_only_changes_top_level_match() {
    let body = json!({
        "model": "m",
        "prompt_cache_key": "old-session",
        "messages": [{"role": "user", "content": "{\"prompt_cache_key\":\"old-session\"} prompt_cache_key"}],
    });
    let rebound = rebind_prompt_cache_key(&body, "new-session");
    assert_eq!(rebound["prompt_cache_key"], "new-session");
    assert_eq!(
        rebound["messages"][0]["content"],
        "{\"prompt_cache_key\":\"old-session\"} prompt_cache_key"
    );
    // A client-owned key (Claude Code's own conversation id) is rebound too.
    let client_owned = json!({"model": "m", "prompt_cache_key": "claude-conversation"});
    assert_eq!(
        rebind_prompt_cache_key(&client_owned, "new-session")["prompt_cache_key"],
        "new-session"
    );
    let plain = json!({"model": "m", "messages": []});
    assert_eq!(rebind_prompt_cache_key(&plain, "new-session"), plain);
    let numeric = json!({"model": "m", "prompt_cache_key": 42});
    assert_eq!(rebind_prompt_cache_key(&numeric, "new-session"), numeric);
}

// go: internal/proxy/executor/free_pi_session_test.go::TestFreePiOwnershipRecoveryResetsAndRebindsPromptCacheKey
#[tokio::test]
async fn go_free_pi_ownership_recovery_resets_and_rebinds_prompt_cache_key() {
    let _serial = serial().await;
    let token = token_for("user_owned_recovery");
    let base_session = free_pi_session_id(&token);
    let seen = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let resets = Arc::new(AtomicUsize::new(0));
    let (log, reset_hits) = (seen.clone(), resets.clone());
    let base = spawn_mock(move |req| {
        if is_reset(&req) {
            reset_hits.fetch_add(1, Ordering::SeqCst);
            return MockResp::json(200, r#"{"released":true}"#);
        }
        let mut seen = log.lock();
        seen.push((header(&req.headers, "x-session-id"), cache_key(&req.body)));
        if seen.len() == 1 {
            return MockResp::json(200, OWNERSHIP_REFUSAL_BODY);
        }
        MockResp::json(200, JSON_COMPLETION)
    })
    .await;
    let mut req = request(&base, &token, json!({}), false);
    req.body["prompt_cache_key"] = json!(base_session);
    let out = run(&executor(Some(Arc::default())), req).await;
    assert_eq!(out.status, 200, "{}", out.body);
    let seen = seen.lock();
    assert_eq!((seen.len(), resets.load(Ordering::SeqCst)), (2, 1));
    assert_eq!(seen[0], (base_session.clone(), base_session.clone()));
    assert_ne!(
        seen[1].0, base_session,
        "recovery reused the refused base session"
    );
    assert_eq!(
        seen[1].1, seen[1].0,
        "prompt_cache_key must follow the new session"
    );
    assert!(!out.body.contains("belongs to another free-pi account"));
}

// go: internal/proxy/executor/free_pi_session_test.go::TestFreePiOwnershipRecoveryFreesSlotOnFreshSession409
#[tokio::test]
async fn go_free_pi_ownership_recovery_frees_slot_on_fresh_session_409() {
    let _serial = serial().await;
    let chat = Arc::new(AtomicUsize::new(0));
    let resets = Arc::new(AtomicUsize::new(0));
    let (chat_hits, reset_hits) = (chat.clone(), resets.clone());
    let base = spawn_mock(move |req| {
        if is_reset(&req) {
            reset_hits.fetch_add(1, Ordering::SeqCst);
            return MockResp::json(200, r#"{"released":true}"#);
        }
        match chat_hits.fetch_add(1, Ordering::SeqCst) + 1 {
            1 => MockResp::json(200, OWNERSHIP_REFUSAL_BODY),
            2 => MockResp::json(409, CONFLICT_BODY),
            _ => MockResp::json(200, JSON_COMPLETION),
        }
    })
    .await;
    let req = request(&base, &token_for("user_owned_409"), json!({}), false);
    let out = run(&executor(Some(Arc::default())), req).await;
    assert_eq!(out.status, 200, "{}", out.body);
    assert_eq!(
        chat.load(Ordering::SeqCst),
        3,
        "refusal, fresh-session 409, recovered replay"
    );
    assert_eq!(resets.load(Ordering::SeqCst), 2);
}

// go: internal/proxy/executor/free_pi_session_test.go::TestFreePiOwnershipRefusalIsDetected
#[test]
fn go_free_pi_ownership_refusal_is_detected() {
    let refusal = ownership_refusal_in_body(OWNERSHIP_REFUSAL_BODY.as_bytes())
        .expect("the 200-body refusal was not detected");
    assert_eq!(refusal.status, 403);
    assert!(refusal.message.contains("one account per person"));
}

// go: internal/proxy/executor/free_pi_session_test.go::TestFreePiOwnershipRefusalIsNotForwardedAsAnAnswer
#[tokio::test]
async fn go_free_pi_ownership_refusal_is_not_forwarded_as_an_answer() {
    let _serial = serial().await;
    let base = spawn_mock(|_| MockResp::json(200, OWNERSHIP_REFUSAL_BODY)).await;
    let out = run(
        &executor(None),
        request(&base, "free-pi-jwt", json!({}), false),
    )
    .await;
    assert_eq!(out.status, 403);
    assert!(out.body.contains("one account per person"), "{}", out.body);
}

// go: internal/proxy/executor/free_pi_session_test.go::TestFreePiOwnershipRefusalRotatesSessionAndSucceeds
#[tokio::test]
async fn go_free_pi_ownership_refusal_rotates_session_and_succeeds() {
    let _serial = serial().await;
    let sessions = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = sessions.clone();
    let base = spawn_mock(move |req| {
        let mut sessions = log.lock();
        sessions.push(header(&req.headers, "x-session-id"));
        if sessions.len() == 1 {
            return MockResp::json(200, OWNERSHIP_REFUSAL_BODY).with("retry-after", "9");
        }
        MockResp::json(200, JSON_COMPLETION).with("retry-after", "3")
    })
    .await;
    let token = token_for("user_ownership_rotate");
    let out = run(&executor(None), request(&base, &token, json!({}), false)).await;
    assert_eq!(out.status, 200, "{}", out.body);
    assert!(!out.body.contains("belongs to another free-pi account"));
    assert_eq!(header(&out.headers, "retry-after"), "3");
    let sessions = sessions.lock();
    assert_eq!(sessions.len(), 3, "refusal, reset, rotated retry");
    assert_ne!(sessions[1], sessions[2]);
    assert_ne!(sessions[2], sessions[0], "rotated differs from original");
    assert!(
        is_valid_uuidv7(&sessions[2]),
        "rotated is UUIDv7: {}",
        sessions[2]
    );
}

// go: internal/proxy/executor/free_pi_session_test.go::TestFreePiOwnershipRefusalTwiceStillFails
#[tokio::test]
async fn go_free_pi_ownership_refusal_twice_still_fails() {
    let _serial = serial().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let hits = calls.clone();
    let base = spawn_mock(move |_| {
        hits.fetch_add(1, Ordering::SeqCst);
        MockResp::json(200, OWNERSHIP_REFUSAL_BODY)
    })
    .await;
    let out = run(
        &executor(None),
        request(&base, &token_for("user_ownership_twice"), json!({}), false),
    )
    .await;
    assert_eq!(out.status, 403);
    assert!(out.body.contains("one account per person"));
    assert_eq!(
        calls.load(Ordering::SeqCst),
        3,
        "refusal, reset, one rotated retry"
    );
}

// go: internal/proxy/executor/free_pi_session_test.go::TestFreePiStreamOwnershipRefusalRotatesSessionAndSucceeds
#[tokio::test]
async fn go_free_pi_stream_ownership_refusal_rotates_session_and_succeeds() {
    let _serial = serial().await;
    let sessions = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = sessions.clone();
    let base = spawn_mock(move |req| {
        let mut sessions = log.lock();
        sessions.push(header(&req.headers, "x-session-id"));
        if sessions.len() == 1 {
            return MockResp::sse(OWNERSHIP_REFUSAL_SSE).with("retry-after", "9");
        }
        MockResp::sse(SSE_STREAM).with("retry-after", "3")
    })
    .await;
    let token = token_for("user_stream_rotate");
    let out = run(&executor(None), request(&base, &token, json!({}), true)).await;
    assert!(header(&out.headers, "content-type").starts_with("text/event-stream"));
    assert_eq!(header(&out.headers, "retry-after"), "3");
    assert!(
        !out.body.contains("belongs to another Freepi account"),
        "{}",
        out.body
    );
    assert!(out.body.contains("chat.completion.chunk") && out.body.contains("[DONE]"));
    let sessions = sessions.lock();
    assert_eq!(sessions.len(), 3, "refusal stream, reset, rotated retry");
    assert_ne!(
        sessions[0], sessions[2],
        "rotated session differs from original"
    );
    assert!(
        is_valid_uuidv7(&sessions[2]),
        "rotated is UUIDv7: {}",
        sessions[2]
    );
}

// go: internal/proxy/executor/free_pi_session_test.go::TestFreePiStreamOwnershipRecoveryRebindsClientCacheKey
#[tokio::test]
async fn go_free_pi_stream_ownership_recovery_rebinds_client_cache_key() {
    let _serial = serial().await;
    let token = token_for("user_stream_clientkey");
    let base_session = free_pi_session_id(&token);
    const CLIENT_KEY: &str = "claude-code-conversation-123";
    let seen = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let resets = Arc::new(AtomicUsize::new(0));
    let (log, reset_hits) = (seen.clone(), resets.clone());
    let base = spawn_mock(move |req| {
        if is_reset(&req) {
            reset_hits.fetch_add(1, Ordering::SeqCst);
            return MockResp::json(200, r#"{"released":true}"#);
        }
        let mut seen = log.lock();
        seen.push((header(&req.headers, "x-session-id"), cache_key(&req.body)));
        if seen.len() == 1 {
            return MockResp::sse(OWNERSHIP_REFUSAL_SSE);
        }
        MockResp::sse(SSE_STREAM)
    })
    .await;
    let mut req = request(&base, &token, json!({}), true);
    req.body["prompt_cache_key"] = json!(CLIENT_KEY);
    // A stale per-provider override pinning the refused session must not win.
    req.upstream
        .headers
        .push(("x-session-id".into(), base_session.clone()));
    let out = run(&executor(Some(Arc::default())), req).await;
    assert_eq!(out.status, 200, "{}", out.body);
    let seen = seen.lock();
    assert_eq!((seen.len(), resets.load(Ordering::SeqCst)), (2, 1));
    assert_eq!(seen[0], (base_session.clone(), CLIENT_KEY.to_owned()));
    assert_ne!(
        seen[1].0, base_session,
        "static override resurrected the locked session"
    );
    assert_eq!(
        seen[1].1, seen[1].0,
        "client identity leaked into the replay"
    );
    assert!(!out.body.contains("belongs to another Freepi account"));
}

// go: internal/proxy/executor/free_pi_session_test.go::TestFreePiStreamOwnershipRefusalTwiceStillFails
#[tokio::test]
async fn go_free_pi_stream_ownership_refusal_twice_still_fails() {
    let _serial = serial().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let hits = calls.clone();
    let base = spawn_mock(move |_| {
        hits.fetch_add(1, Ordering::SeqCst);
        MockResp::sse(OWNERSHIP_REFUSAL_SSE)
    })
    .await;
    let out = run(
        &executor(None),
        request(&base, &token_for("user_stream_twice"), json!({}), true),
    )
    .await;
    assert_eq!(out.status, 403);
    assert!(out.body.contains("one account per person"));
    assert!(
        !out.body.contains("data:"),
        "refusal bytes reached the client"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 3);
}

// go: internal/proxy/executor/free_pi_session_test.go::TestFreePiStreamGenuineMarkerAnswerSurvives
#[tokio::test]
async fn go_free_pi_stream_genuine_marker_answer_survives() {
    let _serial = serial().await;
    let stream = "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"free-pi says: This conversation belongs to another free-pi account. Sharing or rotating accounts isn't allowed; use one account per person. That is why it failed.\"},\"finish_reason\":null}]}\n\ndata: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":120,\"completion_tokens\":47,\"total_tokens\":167}}\n\ndata: [DONE]\n\n";
    let calls = Arc::new(AtomicUsize::new(0));
    let hits = calls.clone();
    let base = spawn_mock(move |_| {
        hits.fetch_add(1, Ordering::SeqCst);
        MockResp::sse(stream)
    })
    .await;
    let out = run(
        &executor(None),
        request(&base, &token_for("user_stream_genuine"), json!({}), true),
    )
    .await;
    assert!(out.body.contains("That is why it failed."), "{}", out.body);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

// go: internal/proxy/executor/free_pi_session_test.go::TestFreePiStreamLongAnswerIsRelayedIntact
#[tokio::test]
async fn go_free_pi_stream_long_answer_is_relayed_intact() {
    let _serial = serial().await;
    let mut stream = String::new();
    for index in 0..40 {
        stream.push_str(&format!("data: {{\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m\",\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"word{index} \"}},\"finish_reason\":null}}]}}\n\n"));
    }
    stream.push_str("data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":40,\"total_tokens\":50}}\n\ndata: [DONE]\n\n");
    let served = stream.clone();
    let base = spawn_mock(move |_| MockResp::sse(&served)).await;
    let out = run(
        &executor(None),
        request(&base, &token_for("user_stream_long"), json!({}), true),
    )
    .await;
    assert_eq!(out.body, stream);
}

// go: internal/proxy/executor/free_pi_session_test.go::TestFreePiGenuineAnswerOnAccountSharingSurvives
#[tokio::test]
async fn go_free_pi_genuine_answer_on_account_sharing_survives() {
    let _serial = serial().await;
    let body = r#"{
  "id": "chatcmpl-freepi-real",
  "object": "chat.completion",
  "model": "deepseek/deepseek-v4-flash",
  "choices": [{
    "index": 0,
    "message": {
      "role": "assistant",
      "content": "free-pi says: This conversation belongs to another free-pi account. Sharing or rotating accounts isn't allowed; use one account per person. That is why the request failed."
    },
    "finish_reason": "stop"
  }],
  "usage": {"prompt_tokens": 120, "completion_tokens": 47, "total_tokens": 167}
}"#;
    assert!(ownership_refusal_in_body(body.as_bytes()).is_none());
    let base = spawn_mock(move |_| MockResp::json(200, body)).await;
    let out = run(
        &executor(None),
        request(&base, "free-pi-jwt", json!({}), false),
    )
    .await;
    assert_eq!(out.status, 200);
}

// go: internal/proxy/executor/free_pi_session_test.go::TestFreePiOwnershipRefusalRequiresZeroUsage
#[test]
fn go_free_pi_ownership_refusal_requires_zero_usage() {
    let with_spend =
        OWNERSHIP_REFUSAL_BODY.replacen("\"completion_tokens\": 0", "\"completion_tokens\": 12", 1);
    assert!(ownership_refusal_in_body(with_spend.as_bytes()).is_none());
    let unrelated = OWNERSHIP_REFUSAL_BODY.replacen(
        "This conversation belongs to another free-pi account. Sharing or rotating accounts isn't allowed; use one account per person.",
        "Here is the weather in Dhaka.",
        1,
    );
    assert!(ownership_refusal_in_body(unrelated.as_bytes()).is_none());
}

// --- free_pi_test.go -----------------------------------------------------------

// go: internal/proxy/executor/free_pi_test.go::TestFreePiForward_SendsSessionHeadersAndLeavesBodyAlone
#[tokio::test]
async fn go_free_pi_forward_sends_session_headers_and_leaves_body_alone() {
    let _serial = serial().await;
    version_stub(&[r#"{"min":"0.6.28","latest":"0.6.46"}"#]).await;
    let captured = Arc::new(Mutex::new(None::<(HeaderMap, Bytes)>));
    let slot = captured.clone();
    let base = spawn_mock(move |req| {
        *slot.lock() = Some((req.headers, req.body));
        MockResp::json(200, JSON_COMPLETION)
    })
    .await;
    let token = token_for("user_abc");
    let req = request(&base, &token, json!({}), false);
    let sent_body = req.body.clone();
    let out = run(&executor(None), req).await;
    let (headers, body) = captured.lock().clone().expect("upstream saw a request");
    assert_eq!(header(&headers, "authorization"), format!("Bearer {token}"));
    assert!(!header(&headers, "x-session-id").is_empty());
    assert_eq!(
        header(&headers, "x-client-version"),
        version::CLIENT_VERSION
    );
    assert_eq!(header(&headers, "content-type"), "application/json");
    // The pi preamble is prepended; the client's own messages follow it.
    let upstream_body: Value = serde_json::from_slice(&body).unwrap();
    let messages = upstream_body["messages"].as_array().unwrap();
    assert_eq!(messages[0]["role"], "system");
    assert!(
        messages[0]["content"]
            .as_str()
            .unwrap()
            .starts_with("You are an expert coding assistant")
    );
    assert!(messages[0]["content"].as_str().unwrap().contains("<tools>"));
    let client_messages = sent_body["messages"].as_array().unwrap();
    assert_eq!(&messages[1..], client_messages.as_slice());
    assert_eq!(out.status, 200);
    assert!(out.body.contains("chat.completion"));
}

// go: internal/proxy/executor/free_pi_test.go::TestFreePiForward_StreamsSSE
#[tokio::test]
async fn go_free_pi_forward_streams_sse() {
    let _serial = serial().await;
    let base = spawn_mock(|req| {
        assert_eq!(header(&req.headers, "accept"), "text/event-stream");
        MockResp::sse(SSE_STREAM)
    })
    .await;
    let out = run(
        &executor(None),
        request(&base, &token_for("user_stream"), json!({}), true),
    )
    .await;
    assert!(header(&out.headers, "content-type").starts_with("text/event-stream"));
    assert!(out.body.contains("chat.completion.chunk"), "{}", out.body);
    assert!(out.body.contains("[DONE]"));
}

// go: internal/proxy/executor/free_pi_test.go::TestFreePiForward_DoesNotLaunderStatusInto200
#[tokio::test]
async fn go_free_pi_forward_does_not_launder_status_into_200() {
    let _serial = serial().await;
    let base = spawn_mock(|_| MockResp::json(409, CONFLICT_BODY)).await;
    let req = request(
        &base,
        &token_for("user_conflict"),
        json!({"freePiAutoReset": false}),
        false,
    );
    let out = run(&executor(None), req).await;
    assert_eq!(out.status, 409);
    assert!(
        out.body.contains(CODE_CONCURRENT_SESSION),
        "lost the upstream envelope"
    );
}

// go: internal/proxy/executor/free_pi_test.go::TestFreePiForward_Non200IsAnUpstreamError
#[tokio::test]
async fn go_free_pi_forward_non_200_is_an_upstream_error() {
    let _serial = serial().await;
    for (status, body) in [
        (401u16, r#"{"error":{"message":"unauthorized"}}"#.to_owned()),
        (
            403,
            format!(r#"{{"code":"ads_not_showing","message":"{AD_GATE_MESSAGE}"}}"#),
        ),
        (500, r#"{"error":"upstream down"}"#.to_owned()),
    ] {
        let served = body.clone();
        let base = spawn_mock(move |_| MockResp::json(status, &served)).await;
        let out = run(
            &executor(None),
            request(&base, &token_for("user_err"), json!({}), false),
        )
        .await;
        assert_eq!(out.status, status);
        assert_eq!(out.body, body);
    }
}

// go: internal/proxy/executor/free_pi_test.go::TestFreePiForward_RequiresToken
#[tokio::test]
async fn go_free_pi_forward_requires_token() {
    let req = request("http://127.0.0.1:1", "", json!({}), false);
    assert!(executor(None).execute(req).await.is_err());
}

// --- free_pi_version_test.go -------------------------------------------------------

// go: internal/proxy/executor/free_pi_version_test.go::TestFreePiForward_426RefreshesTheVersionAndRetriesOnce
#[tokio::test]
async fn go_free_pi_forward_426_refreshes_the_version_and_retries_once() {
    let _serial = serial().await;
    version_stub(&[
        r#"{"min":"0.6.2","latest":"0.6.10"}"#,
        r#"{"min":"0.6.16","latest":"0.8"}"#,
    ])
    .await;
    let (base, seen) = version_recorder(|attempt| {
        if attempt == 1 {
            return MockResp::json(426, r#"{"error":{"code":"client_outdated","message":"your free-pi-cli is below the required minimum (0.6.16); update with: npx free-pi-cli@latest"}}"#);
        }
        MockResp::json(200, JSON_COMPLETION)
    })
    .await;
    let req = request(
        &base,
        &token_for("user_version_retry"),
        json!({"freePiClientVersion": "0.6.10"}),
        false,
    );
    let out = run(&executor(None), req).await;
    let versions = seen.lock().clone();
    assert_eq!(
        versions,
        ["0.6.10", "0.8"],
        "refusal plus one retry on the refreshed floor"
    );
    assert_eq!(out.status, 200);
}

// go: internal/proxy/executor/free_pi_version_test.go::TestFreePiForward_UpgradeRequired426SendsPublishedReleaseAndRetries
#[tokio::test]
async fn go_free_pi_forward_upgrade_required_426_sends_published_release_and_retries() {
    let _serial = serial().await;
    version_stub(&[r#"{"min":"0.6.28","latest":"0.6.28"}"#]).await;
    let (base, seen) = version_recorder(|attempt| {
        if attempt == 1 {
            return MockResp::json(426, r#"{"code":"upgrade_required","message":"This free-pi-cli version is not an official release. Install the official CLI with: npx free-pi-cli@latest","error":{"message":"This free-pi-cli version is not an official release.","code":"upgrade_required","type":"free_pi_error"}}"#);
        }
        MockResp::json(200, JSON_COMPLETION)
    })
    .await;
    let req = request(
        &base,
        &token_for("user_upgrade_required"),
        json!({"freePiClientVersion": "0.7"}),
        false,
    );
    let out = run(&executor(None), req).await;
    assert_eq!(seen.lock().clone(), ["0.6.28", "0.6.28"]);
    assert_eq!(out.status, 200);
}

// go: internal/proxy/executor/free_pi_version_test.go::TestFreePiForward_UpgradeRequired426WithoutFeedReportsOriginal
#[tokio::test]
async fn go_free_pi_forward_upgrade_required_426_without_feed_reports_original() {
    let _serial = serial().await;
    let (base, seen) = version_recorder(|_| {
        MockResp::json(
            426,
            r#"{"code":"upgrade_required","message":"not an official release"}"#,
        )
    })
    .await;
    let out = run(
        &executor(None),
        request(&base, &token_for("user_upgrade_no_feed"), json!({}), false),
    )
    .await;
    assert_eq!(out.status, 426);
    assert_eq!(
        seen.lock().len(),
        1,
        "a failed refresh must not spend a retry"
    );
}

// go: internal/proxy/executor/free_pi_version_test.go::TestFreePiForward_SendsThePublishedVersionWithoutSeeingA426
#[tokio::test]
async fn go_free_pi_forward_sends_the_published_version_without_seeing_a_426() {
    let _serial = serial().await;
    version_stub(&[r#"{"min":"0.6.16","latest":"0.7.2"}"#]).await;
    let (base, seen) = version_recorder(|_| MockResp::json(200, JSON_COMPLETION)).await;
    let req = request(
        &base,
        &token_for("user_version_prevent"),
        json!({"freePiClientVersion": "0.6.10"}),
        false,
    );
    run(&executor(None), req).await;
    assert_eq!(
        seen.lock().clone(),
        ["0.7.2"],
        "the stale pin must not reach the wire"
    );
}

// go: internal/proxy/executor/free_pi_version_test.go::TestFreePiForward_DoesNotRetryWhenTheFloorDoesNotAdvance
#[tokio::test]
async fn go_free_pi_forward_does_not_retry_when_the_floor_does_not_advance() {
    let _serial = serial().await;
    version_stub(&[r#"{"min":"0.6.16","latest":"0.7"}"#]).await;
    let (base, seen) =
        version_recorder(|_| MockResp::json(426, r#"{"error":{"code":"client_outdated"}}"#)).await;
    let req = request(
        &base,
        &token_for("user_version_same"),
        json!({"freePiClientVersion": "0.7"}),
        false,
    );
    let out = run(&executor(None), req).await;
    assert_eq!(out.status, 426);
    assert_eq!(
        seen.lock().len(),
        1,
        "an unchanged header must not be replayed"
    );
}

// go: internal/proxy/executor/free_pi_version_test.go::TestFreePiForward_ManualClientVersionOverrideWins
#[tokio::test]
async fn go_free_pi_forward_manual_client_version_override_wins() {
    let _serial = serial().await;
    for name in ["x-client-version", "X-Client-Version"] {
        version_stub(&[r#"{"min":"0.6.28","latest":"0.6.29"}"#]).await;
        let (base, seen) = version_recorder(|_| MockResp::json(200, JSON_COMPLETION)).await;
        let mut req = request(
            &base,
            &token_for(&format!("user_manual_{name}")),
            json!({"freePiClientVersion": "0.6.10"}),
            false,
        );
        req.upstream.headers = vec![(name.into(), "0.5.99".into())];
        run(&executor(None), req).await;
        assert_eq!(
            seen.lock().clone(),
            ["0.5.99"],
            "manual override must win ({name})"
        );
    }
}

// go: internal/proxy/executor/free_pi_version_test.go::TestFreePiForward_NoManualOverrideKeepsAutomaticResolution
#[tokio::test]
async fn go_free_pi_forward_no_manual_override_keeps_automatic_resolution() {
    let _serial = serial().await;
    version_stub(&[r#"{"min":"0.6.28","latest":"0.6.29"}"#]).await;
    let (base, seen) = version_recorder(|_| MockResp::json(200, JSON_COMPLETION)).await;
    let req = request(
        &base,
        &token_for("user_no_override"),
        json!({"freePiClientVersion": "0.6.10"}),
        false,
    );
    run(&executor(None), req).await;
    assert_eq!(seen.lock().clone(), ["0.6.29"]);
}

// go: internal/proxy/executor/free_pi_version_test.go::TestFreePiForward_ManualOverride426IsNotRetried
#[tokio::test]
async fn go_free_pi_forward_manual_override_426_is_not_retried() {
    let _serial = serial().await;
    version_stub(&[r#"{"min":"0.6.28","latest":"0.6.29"}"#]).await;
    let (base, seen) = version_recorder(|_| {
        MockResp::json(
            426,
            r#"{"code":"upgrade_required","message":"not an official release"}"#,
        )
    })
    .await;
    let mut req = request(&base, &token_for("user_manual_426"), json!({}), false);
    req.upstream.headers = vec![("x-client-version".into(), "0.5.99".into())];
    let out = run(&executor(None), req).await;
    assert_eq!(out.status, 426);
    assert_eq!(
        seen.lock().len(),
        1,
        "a manual override must not be overridden by a retry"
    );
}

// Busbar 1.0.80: fresh turn id per request, no ad context, and one account's cost arm never
// reaches another.
#[tokio::test]
async fn free_pi_turn_headers_and_per_account_cost_arm() {
    let _serial = serial().await;
    version_stub(&[r#"{"min":"0.6.28","latest":"0.6.46","cost_experiment":{"arm":"arm-a"}}"#])
        .await;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let chats = Arc::new(AtomicUsize::new(0));
    let chat_count = chats.clone();
    let ads = Arc::new(AtomicUsize::new(0));
    let ad_count = ads.clone();
    let base = spawn_mock(move |req| {
        if req.path == "/ads/next" {
            ad_count.fetch_add(1, Ordering::SeqCst);
            return MockResp::json(
                200,
                r#"{"ad_id":"ad-1","click_token":"turn-ad","creative":{}}"#,
            );
        }
        if req.path == "/ads/impression" {
            return MockResp::json(200, "{}");
        }
        chat_count.fetch_add(1, Ordering::SeqCst);
        log.lock().push(
            [
                "x-turn-id",
                "x-ad-context",
                "x-freepi-tool-errors",
                "x-freepi-cost-exp",
                "x-client-version",
            ]
            .map(|name| header(&req.headers, name)),
        );
        MockResp::json(200, JSON_COMPLETION)
    })
    .await;
    for account in ["user_arm_a", "user_arm_a", "user_arm_b"] {
        run(
            &executor(None),
            request(&base, &token_for(account), json!({}), false),
        )
        .await;
    }
    // Background registration calls also hit mock; keep only chat requests with turn IDs.
    let seen: Vec<_> = seen
        .lock()
        .iter()
        .filter(|h| !h[0].is_empty())
        .cloned()
        .collect();
    assert_eq!(seen.len(), 3, "three chat calls expected: {seen:?}");
    assert_eq!(ads.load(Ordering::SeqCst), 2);
    assert!(
        seen.iter()
            .all(|h| h[1] == "none" && h[2] == "v1:" && h[4] == "0.6.46"),
        "{seen:?}"
    );
    assert_ne!(seen[0][0], seen[1][0]);
    assert_eq!(
        (
            seen[0][3].as_str(),
            seen[1][3].as_str(),
            seen[2][3].as_str()
        ),
        ("arm-a", "arm-a", "")
    );
}

#[tokio::test]
async fn free_pi_version_400_is_retried_once_and_a_session_400_is_not() {
    let _serial = serial().await;
    version_stub(&[
        r#"{"min":"0.6.28","latest":"0.6.46"}"#,
        r#"{"min":"0.6.47","latest":"0.6.47"}"#,
    ])
    .await;
    let (base, versions) = version_recorder(|call| {
        if call == 1 {
            MockResp::json(400, r#"{"message":"this client version is outdated"}"#)
        } else {
            MockResp::json(200, JSON_COMPLETION)
        }
    })
    .await;
    let out = run(
        &executor(None),
        request(&base, &token_for("user_v400"), json!({}), false),
    )
    .await;
    assert_eq!(out.status, 200);
    assert_eq!(*versions.lock(), ["0.6.46", "0.6.47"]);
    assert!(!names_version(br#"{"message":"session version conflict"}"#));
}

#[tokio::test]
async fn free_pi_ads_required_fetches_reports_and_retries_once_with_ad_token() {
    let _serial = serial().await;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let chats = Arc::new(AtomicUsize::new(0));
    let chat_count = chats.clone();
    let ad_calls = Arc::new(AtomicUsize::new(0));
    let ad_count = ad_calls.clone();
    let base = spawn_mock(move |req| match req.path.as_str() {
        "/ads/next" => {
            let turn = header(&req.headers, "x-turn-id");
            let gravity = base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(header(&req.headers, "x-gravity-context"))
                .unwrap();
            let gravity: Value = serde_json::from_slice(&gravity).unwrap();
            assert_eq!(gravity["userId"].as_str().unwrap().len(), 64);
            assert!(!gravity["sessionId"].as_str().unwrap().is_empty());
            assert_eq!(header(&req.headers, "x-ad-context"), "none");
            assert_eq!(header(&req.headers, "x-ad-trigger"), "user_message");
            assert_eq!(header(&req.headers, "x-ad-layout"), "2");
            assert!(!header(&req.headers, "x-client-os").is_empty());
            assert!(!header(&req.headers, "x-client-arch").is_empty());
            let timezone = header(&req.headers, "x-client-timezone");
            if !cfg!(windows) {
                assert!(!timezone.is_empty());
            }
            assert!(timezone.is_empty() || !timezone.contains(".."));
            let locale = header(&req.headers, "x-client-locale");
            if !cfg!(windows) {
                assert!(!locale.is_empty());
            }
            assert!(locale.is_empty() || !locale.contains(".."));
            assert_eq!(header(&req.headers, "content-type"), "application/json");
            assert!(!header(&req.headers, "x-gravity-context").is_empty());
            assert!(!header(&req.headers, "authorization").is_empty());
            log.lock()
                .push(("next".to_owned(), turn, String::new(), String::new()));
            ad_count.fetch_add(1, Ordering::SeqCst);
            MockResp::json(
                200,
                r#"{"ad_id":"ad-1","click_token":"click-1","creative":{}}"#,
            )
        }
        "/ads/impression" => {
            log.lock().push((
                "impression".to_owned(),
                header(&req.headers, "x-session-id"),
                String::from_utf8_lossy(&req.body).into_owned(),
                String::new(),
            ));
            MockResp::json(200, "{}")
        }
        _ => {
            let attempt = chat_count.fetch_add(1, Ordering::SeqCst);
            log.lock().push((
                "chat".to_owned(),
                header(&req.headers, "x-turn-id"),
                header(&req.headers, "x-freepi-ad-token"),
                header(&req.headers, "user-agent"),
            ));
            if attempt == 0 {
                MockResp::json(
                    403,
                    r#"{"code":"ads_required","message":"Ads are required."}"#,
                )
            } else {
                MockResp::json(200, JSON_COMPLETION)
            }
        }
    })
    .await;
    let out = run(
        &executor(None),
        request(&base, &token_for("user_ads"), json!({}), false),
    )
    .await;
    assert_eq!(out.status, 200, "{}", out.body);
    let seen = seen.lock();
    assert_eq!(chats.load(Ordering::SeqCst), 2);
    assert_eq!(ad_calls.load(Ordering::SeqCst), 1);
    let next = seen
        .iter()
        .find(|entry| entry.0 == "next")
        .expect("ad fetch");
    let impression = seen
        .iter()
        .find(|entry| entry.0 == "impression")
        .expect("impression report");
    let chat = seen
        .iter()
        .filter(|entry| entry.0 == "chat")
        .collect::<Vec<_>>();
    assert_eq!(next.1, chat[0].1, "ad and completion must share turn id");
    assert_eq!(chat[0].2, "");
    assert_eq!(chat[1].2, "click-1");
    let body: Value = serde_json::from_str(&impression.2).unwrap();
    assert_eq!(body["ad_id"], "ad-1");
    assert_eq!(body["click_token"], "click-1");
    assert!(body.get("imp_fired").is_none());
}

#[tokio::test]
async fn free_pi_ads_required_stops_after_second_gate() {
    let _serial = serial().await;
    let chats = Arc::new(AtomicUsize::new(0));
    let chat_count = chats.clone();
    let ads = Arc::new(AtomicUsize::new(0));
    let ad_count = ads.clone();
    let base = spawn_mock(move |req| match req.path.as_str() {
        "/ads/next" => {
            ad_count.fetch_add(1, Ordering::SeqCst);
            MockResp::json(
                200,
                r#"{"ad_id":"ad-1","click_token":"click-1","creative":{}}"#,
            )
        }
        "/ads/impression" => MockResp::json(200, "{}"),
        _ => {
            chat_count.fetch_add(1, Ordering::SeqCst);
            MockResp::json(
                403,
                r#"{"code":"ads_required","message":"Ads are required."}"#,
            )
        }
    })
    .await;
    let out = run(
        &executor(None),
        request(&base, &token_for("user_ads_retry_fail"), json!({}), false),
    )
    .await;
    assert_eq!(out.status, 403);
    assert_eq!(chats.load(Ordering::SeqCst), 2, "must stop after one retry");
    assert_eq!(
        ads.load(Ordering::SeqCst),
        1,
        "must not register another ad on retry"
    );
}

#[tokio::test]
async fn free_pi_ads_required_without_an_ad_stays_best_effort() {
    let _serial = serial().await;
    let chats = Arc::new(AtomicUsize::new(0));
    let chat_count = chats.clone();
    let base = spawn_mock(move |req| {
        if req.path == "/ads/next" {
            return MockResp {
                status: 204,
                headers: Vec::new(),
                body: Vec::new(),
            };
        }
        chat_count.fetch_add(1, Ordering::SeqCst);
        MockResp::json(
            403,
            r#"{"code":"ads_required","message":"Ads are required."}"#,
        )
    })
    .await;
    let out = run(
        &executor(None),
        request(&base, &token_for("user_ads_no_ad"), json!({}), false),
    )
    .await;
    assert_eq!(out.status, 403);
    assert!(out.body.contains(r#""code":"ads_required""#));
    assert_eq!(chats.load(Ordering::SeqCst), 1);
}
