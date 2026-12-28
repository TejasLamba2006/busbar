use super::*;
use crate::providers::test_support::{MockReq, MockResp, header, spawn_mock};
use parking_lot::Mutex as PlMutex;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Session and catalog caches are process-global (as in Go, where tests run sequentially).
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn serial() -> tokio::sync::MutexGuard<'static, ()> {
    let guard = SERIAL.lock().await;
    CATALOGS.lock().clear();
    guard
}

fn client() -> crate::relay::EgressClient {
    reqwest::Client::new().into()
}

fn dyn_store(store: &Arc<MemLeaseStore>) -> Arc<dyn LeaseStore> {
    store.clone()
}

/// In-memory store with real expiry semantics (two "processes" share one instance).
#[derive(Default)]
struct MemLeaseStore {
    rows: PlMutex<HashMap<String, crate::lease::Lease>>,
}

#[async_trait]
impl LeaseStore for MemLeaseStore {
    async fn read_lease(&self, scope: &str, key: &str) -> Result<Option<crate::lease::Lease>> {
        let rows = self.rows.lock();
        Ok(rows
            .get(&format!("{scope}\0{key}"))
            .filter(|lease| lease.expires_at > SystemTime::now())
            .cloned())
    }
    async fn acquire_lease(
        &self,
        scope: &str,
        key: &str,
        value: &str,
        ttl: Duration,
    ) -> Result<bool> {
        let mut rows = self.rows.lock();
        let id = format!("{scope}\0{key}");
        if rows
            .get(&id)
            .is_some_and(|lease| lease.expires_at > SystemTime::now())
        {
            return Ok(false);
        }
        rows.insert(
            id,
            crate::lease::Lease {
                scope: scope.into(),
                key: key.into(),
                value: value.into(),
                expires_at: SystemTime::now() + ttl,
            },
        );
        Ok(true)
    }
    async fn release_lease(&self, scope: &str, key: &str, value: &str) -> Result<()> {
        let mut rows = self.rows.lock();
        let id = format!("{scope}\0{key}");
        if rows.get(&id).is_some_and(|lease| lease.value == value) {
            rows.remove(&id);
        }
        Ok(())
    }
}

fn exec_request(base: &str, token: &str, body: Value) -> ExecRequest {
    ExecRequest {
        stream_recovery_enabled: false,
        stream_length_continuation_enabled: false,
        provider: "freebuff".into(),
        model: "m".into(),
        upstream: crate::Upstream {
            url: format!("{base}/chat/completions"),
            format: busbar_providers::registry::ProviderFormat::OpenAi,
            auth_header: None,
            auth_scheme: busbar_providers::registry::AuthScheme::Bearer,
            headers: Vec::new(),
        },
        credential: token.into(),
        body,
        stream: false,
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

fn upstream_error(error: FbError) -> (u16, Value) {
    match error {
        FbError::Upstream { status, body } => (status, serde_json::from_slice(&body).unwrap()),
        FbError::Other(message) => panic!("want an upstream error, got {message}"),
    }
}

const ACTIVE_SESSION: &str =
    r#"{"status":"active","instanceId":"inst-x","expiresAt":"2099-01-01T00:00:00Z"}"#;
const CHAT_OK: &str = r#"{"choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}]}"#;

// --- freebuff_test.go ----------------------------------------------------------------

// go: internal/proxy/executor/freebuff_test.go::TestFreebuff_EnsureMarker
#[test]
fn go_freebuff_ensure_marker() {
    let mut empty = json!({"messages": []});
    ensure_marker(&mut empty);
    assert_eq!(
        empty["messages"],
        json!([{"role": "system", "content": SYSTEM_MARKER}])
    );

    let mut custom = json!({"messages": [
        {"role": "system", "content": "Custom system prompt"},
        {"role": "user", "content": "Hello"},
    ]});
    ensure_marker(&mut custom);
    assert_eq!(
        custom["messages"][0]["content"],
        format!("{SYSTEM_MARKER}\n\nCustom system prompt")
    );

    let marked = format!("{SYSTEM_MARKER}\n\nCustom prompt");
    let mut already = json!({"messages": [{"role": "system", "content": marked}]});
    ensure_marker(&mut already);
    assert_eq!(already["messages"][0]["content"], marked);

    let mut user_first = json!({"messages": [{"role": "user", "content": "Write code"}]});
    ensure_marker(&mut user_first);
    let messages = user_first["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0]["role"], "system");
    assert_eq!(messages[1]["role"], "user");
}

// go: internal/proxy/executor/freebuff_test.go::TestFreebuff_EnsureEndTurnTool
#[test]
fn go_freebuff_ensure_end_turn_tool() {
    let mut none = json!({});
    ensure_end_turn_tool(&mut none);
    assert!(none.get("tools").is_none());

    let mut without = json!({"tools": [{"type": "function", "function": {"name": "bash"}}]});
    ensure_end_turn_tool(&mut without);
    let tools = without["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 2);
    assert_eq!(tools[1]["function"]["name"], "end_turn");
    assert_eq!(tools[1]["function"]["description"], END_TURN_DESCRIPTION);

    let mut with = json!({"tools": [{"type": "function", "function": {"name": "end_turn"}}]});
    ensure_end_turn_tool(&mut with);
    assert_eq!(with["tools"].as_array().unwrap().len(), 1);
}

// go: internal/proxy/executor/freebuff_test.go::TestFreebuff_RootAgentIdForModel
#[test]
fn go_freebuff_root_agent_id_for_model() {
    for (model, expected) in [
        ("deepseek/deepseek-v4-flash", "base3-free-deepseek-flash"),
        ("deepseek/deepseek-v4-pro", "base3-free-deepseek"),
        (
            "deepseek/deepseek-v4-flash-fast",
            "base3-fast-free-deepseek-flash",
        ),
        ("z-ai/glm-5.2", "base3-free-glm"),
        ("z-ai/glm-5.3-flash", "base3-free-glm-5-3-flash"),
        ("mimo/mimo-v2.5", "base3-free-mimo"),
        ("openai/gpt-5.6-luna", "base3-free-luna"),
        ("openai/gpt-6-luna", "base3-free-luna-6"),
        ("google/gemini-3.8-flash", "base3-free-gemini-3-8-flash"),
        ("upstage/solar-pro4", "base3-free-solar-pro4"),
        ("upstage/solar-mini4", "base3-free-solar-mini4"),
        ("meta/muse-spark-1.2-contributor", "base3-free-muse-spark"),
        ("anthropic/claude-fable-5", "base2-free-fable"),
        ("unknown-model", "base3-free-deepseek-flash"),
    ] {
        assert_eq!(root_agent_id_for_model(model), expected, "model {model}");
    }
}

// go: internal/proxy/executor/freebuff_test.go::TestForwardFreebuff_FullCycle
#[tokio::test]
async fn go_forward_freebuff_full_cycle() {
    let _serial = serial().await;
    let (session_calls, start_calls, finish_calls, chat_calls) = (
        Arc::new(AtomicUsize::new(0)),
        Arc::new(AtomicUsize::new(0)),
        Arc::new(AtomicUsize::new(0)),
        Arc::new(AtomicUsize::new(0)),
    );
    let client_ids = Arc::new(PlMutex::new(Vec::<String>::new()));
    let (sessions, starts, finishes, chats, ids) = (
        session_calls.clone(),
        start_calls.clone(),
        finish_calls.clone(),
        chat_calls.clone(),
        client_ids.clone(),
    );
    let base = spawn_mock(move |req| {
        if req.path == ADMISSION_PATH {
            sessions.fetch_add(1, Ordering::SeqCst);
            assert_eq!(header(&req.headers, "authorization"), "Bearer test-fb-token");
            assert_eq!(header(&req.headers, "x-freebuff-wallet-spend-limit"), "session");
            assert_eq!(header(&req.headers, "x-freebuff-multi-session"), "1");
            return MockResp::json(200, r#"{"status":"active","instanceId":"fb-inst-999","expiresAt":"2030-01-01T00:00:00Z"}"#);
        }
        if req.path == RUN_PATH {
            let body: Value = serde_json::from_slice(&req.body).unwrap();
            return match body["action"].as_str() {
                Some("START") => {
                    starts.fetch_add(1, Ordering::SeqCst);
                    MockResp::json(200, r#"{"runId":"run-xyz-123"}"#)
                }
                _ => {
                    finishes.fetch_add(1, Ordering::SeqCst);
                    MockResp::json(200, "{}")
                }
            };
        }
        if req.path.ends_with("/chat/completions") {
            chats.fetch_add(1, Ordering::SeqCst);
            assert_eq!(header(&req.headers, "x-freebuff-sse-gzip-recovery"), "1");
            let body: Value = serde_json::from_slice(&req.body).unwrap();
            let meta = &body["codebuff"]["codebuff_metadata"];
            assert_eq!(meta["run_id"], "run-xyz-123");
            assert_eq!(meta["freebuff_instance_id"], "fb-inst-999");
            assert_eq!(meta["surface"], "cli");
            assert_eq!(meta["freebuff_multi_session"], "1");
            let client_id = meta["client_id"].as_str().unwrap_or_default().to_owned();
            assert!(!client_id.is_empty());
            assert!(!client_id.starts_with("9router-"));
            ids.lock().push(client_id);
            assert_eq!(header(&req.headers, CLIENT_HEADER), CLIENT_HEADER_VALUE);
            assert_eq!(header(&req.headers, CLIENT_VERSION_HEADER), CLI_VERSION);
            assert!(header(&req.headers, ENV_HEADER).starts_with("v1;"));
            assert_eq!(header(&req.headers, "user-agent"), CHAT_USER_AGENT);
            let first = body["messages"][0]["content"].as_str().unwrap_or_default();
            assert!(first.starts_with(SYSTEM_MARKER), "system prompt missing marker");
            return MockResp::json(200, r#"{"id":"chatcmpl-fb-1","object":"chat.completion","created":12345678,"model":"deepseek/deepseek-v4-flash","choices":[{"index":0,"message":{"role":"assistant","content":"Hello from Freebuff!"},"finish_reason":"stop"}]}"#);
        }
        MockResp::json(404, "{}")
    })
    .await;
    clear_session("test-fb-token", "deepseek/deepseek-v4-flash");
    let executor = FreebuffExecutor { leases: None };
    let body =
        json!({"model":"deepseek/deepseek-v4-flash","messages":[{"role":"user","content":"Hi"}]});
    let response = executor
        .execute(exec_request(&base, "test-fb-token", body.clone()))
        .await
        .unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(session_calls.load(Ordering::SeqCst), 1);
    assert_eq!(start_calls.load(Ordering::SeqCst), 1);
    assert_eq!(chat_calls.load(Ordering::SeqCst), 1);
    assert_eq!(finish_calls.load(Ordering::SeqCst), 1, "run finished once");

    // Second call with the same token + model reuses the session.
    executor
        .execute(exec_request(&base, "test-fb-token", body.clone()))
        .await
        .unwrap();
    assert_eq!(
        session_calls.load(Ordering::SeqCst),
        1,
        "session must be cached"
    );
    assert_eq!(start_calls.load(Ordering::SeqCst), 2);

    // A stored per-account fingerprint is never reused as the client id.
    clear_session("test-fb-token", "deepseek/deepseek-v4-flash");
    let mut third = exec_request(&base, "test-fb-token", body);
    third
        .conn_data
        .insert("fingerprintId".into(), json!("fp-account-123"));
    executor.execute(third).await.unwrap();
    let ids = client_ids.lock();
    let last = ids.last().unwrap();
    assert_ne!(last, "fp-account-123");
    assert!(!last.is_empty());
}

// go: internal/proxy/executor/freebuff_test.go::TestForwardFreebuff_MissingToken
#[tokio::test]
async fn go_forward_freebuff_missing_token() {
    let executor = FreebuffExecutor { leases: None };
    let body = json!({"model":"deepseek/deepseek-v4-flash","messages":[]});
    assert!(
        executor
            .execute(exec_request("http://localhost:1234", "", body))
            .await
            .is_err()
    );
}

// go: internal/proxy/executor/freebuff_test.go::TestForwardFreebuff_InvalidJSON
#[tokio::test]
async fn go_forward_freebuff_invalid_json() {
    let executor = FreebuffExecutor { leases: None };
    // Go posts the raw bytes `invalid-json`; the Rust request body is already a parsed Value,
    // so the unparseable-body case is a non-object value.
    let request = exec_request("http://localhost:1234", "token", json!("invalid-json"));
    assert!(executor.execute(request).await.is_err());
}

// go: internal/proxy/executor/freebuff_test.go::TestFreebuff_RequestSession_ModelLocked_Recovery
#[tokio::test]
async fn go_freebuff_request_session_model_locked_recovery() {
    let _serial = serial().await;
    let base = spawn_mock(|req| {
        if req.path != ADMISSION_PATH {
            return MockResp::json(404, "{}");
        }
        MockResp::json(200, r#"{"status":"model_locked","currentModel":"z-ai/glm-5.3-flash","requestedModel":"z-ai/glm-5.3-flash","instanceId":"inst-recovered-123","expiresAt":"2099-01-01T00:00:00Z"}"#)
    })
    .await;
    let (token, model) = ("tok-recovery-test", "z-ai/glm-5.3-flash");
    clear_session(token, model);
    let session = request_session(None, &client(), &base, token, model, &[])
        .await
        .expect("recovery when requestedModel == currentModel");
    assert_eq!(session.instance_id, "inst-recovered-123");
    let cached = get_session(None, token, model).await.expect("cached");
    assert_eq!(cached.instance_id, "inst-recovered-123");
}

// go: internal/proxy/executor/freebuff_test.go::TestFreebuff_RequestSession_ModelLocked_ConflictError
#[tokio::test]
async fn go_freebuff_request_session_model_locked_conflict_error() {
    let _serial = serial().await;
    let base = spawn_mock(|req| {
        if req.path != ADMISSION_PATH {
            return MockResp::json(404, "{}");
        }
        MockResp::json(409, r#"{"status":"model_locked","currentModel":"z-ai/glm-5.3-flash","requestedModel":"mimo/mimo-v2.5","accessTier":"limited"}"#)
    })
    .await;
    let (token, model) = ("tok-lock-test", "mimo/mimo-v2.5");
    clear_session(token, model);
    let error = request_session(None, &client(), &base, token, model, &[])
        .await
        .expect_err("model_locked mismatch must fail");
    let (status, body) = upstream_error(error);
    assert_eq!(status, 409);
    assert_eq!(body["error"]["type"], "model_locked");
    assert_eq!(body["error"]["code"], "model_locked");
    assert_eq!(body["error"]["currentModel"], "z-ai/glm-5.3-flash");
    assert_eq!(
        body["error"]["message"],
        "Freebuff session is locked to \"z-ai/glm-5.3-flash\" — it cannot serve mimo/mimo-v2.5. Use \"z-ai/glm-5.3-flash\" or wait for the session to expire (~1h)."
    );
}

// go: internal/proxy/executor/freebuff_test.go::TestForwardFreebuff_ModelLocked_Writes409
#[tokio::test]
async fn go_forward_freebuff_model_locked_writes_409() {
    let _serial = serial().await;
    let base = spawn_mock(|req| {
        if req.path == ADMISSION_PATH {
            return MockResp::json(409, r#"{"status":"model_locked","currentModel":"z-ai/glm-5.3-flash","requestedModel":"mimo/mimo-v2.5"}"#);
        }
        MockResp::json(200, "{}")
    })
    .await;
    let (token, model) = ("tok-fwd-lock-test", "mimo/mimo-v2.5");
    clear_session(token, model);
    let response = FreebuffExecutor { leases: None }
        .execute(exec_request(
            &base,
            token,
            json!({"model": model, "messages": [{"role": "user", "content": "hello"}]}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status, 409);
    let ExecBody::Buffered(body) = response.body else {
        panic!("buffered 409 body expected")
    };
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["error"]["type"], "model_locked");
    assert_eq!(body["error"]["code"], "model_locked");
    assert_eq!(body["error"]["currentModel"], "z-ai/glm-5.3-flash");
}

// go: internal/proxy/executor/freebuff_test.go::TestFreebuff_RequestSession_EmptyInstanceID
#[tokio::test]
async fn go_freebuff_request_session_empty_instance_id() {
    let _serial = serial().await;
    let base = spawn_mock(|req| {
        if req.path != ADMISSION_PATH {
            return MockResp::json(404, "{}");
        }
        MockResp::json(200, r#"{"status":"ok","instanceId":""}"#)
    })
    .await;
    let (token, model) = ("tok-empty-instance", "z-ai/glm-5.3-flash");
    clear_session(token, model);
    let error = request_session(None, &client(), &base, token, model, &[])
        .await
        .expect_err("empty instanceId must fail");
    assert!(
        error
            .to_string()
            .contains("freebuff session returned empty instanceId"),
        "{error}"
    );
}

// go: internal/proxy/executor/freebuff_test.go::TestFreebuff_AdmissionCarriesInstanceID
#[tokio::test]
async fn go_freebuff_admission_carries_instance_id() {
    let _serial = serial().await;
    let seen = Arc::new(PlMutex::new(HashMap::<&'static str, String>::new()));
    let log = seen.clone();
    let base = spawn_mock(move |req: MockReq| {
        if req.path != ADMISSION_PATH || req.method != "POST" {
            return MockResp::json(404, "{}");
        }
        let mut log = log.lock();
        log.insert("instance", header(&req.headers, INSTANCE_HEADER));
        log.insert("attempt", header(&req.headers, DESKTOP_ATTEMPT_HEADER));
        log.insert("model", header(&req.headers, "x-freebuff-model"));
        log.insert("version", header(&req.headers, CLIENT_VERSION_HEADER));
        MockResp::json(
            200,
            r#"{"status":"active","instanceId":"srv-1","expiresAt":"2099-01-01T00:00:00Z"}"#,
        )
    })
    .await;
    let (token, model) = ("tok-admission", "m-admission");
    clear_session(token, model);
    let session = request_session(None, &client(), &base, token, model, &[])
        .await
        .unwrap();
    assert_eq!(session.instance_id, "srv-1");
    let seen = seen.lock();
    let instance = &seen["instance"];
    let bare = instance
        .strip_prefix(INSTANCE_PREFIX)
        .unwrap_or_else(|| panic!("instance id {instance:?} lacks the cli: prefix"));
    assert!(
        uuid::Uuid::parse_str(bare).is_ok(),
        "{instance} does not carry a uuid"
    );
    assert_eq!(
        seen["attempt"], bare,
        "attempt header carries the bare uuid"
    );
    assert_eq!(seen["model"], model);
    assert_eq!(seen["version"], CLI_VERSION);
}

// go: internal/proxy/executor/freebuff_test.go::TestFreebuff_ThirdPartyRefusalIsTerminal
#[tokio::test]
async fn go_freebuff_third_party_refusal_is_terminal() {
    let _serial = serial().await;
    let base = spawn_mock(|req| {
        if req.path != ADMISSION_PATH {
            return MockResp::json(404, "{}");
        }
        MockResp::json(403, r#"{"error":"third_party_client_warning","message":"Freebuff free mode only works through the official Freebuff CLI.","strikes":1,"strikeLimit":5}"#)
    })
    .await;
    let (token, model) = ("tok-third-party", "m-third-party");
    clear_session(token, model);
    let error = request_session(None, &client(), &base, token, model, &[])
        .await
        .expect_err("no session expected");
    let FbError::Upstream { status, body } = error else {
        panic!("want a 403 upstream error")
    };
    assert_eq!(status, 403);
    let body = String::from_utf8_lossy(&body);
    assert!(body.contains("official Freebuff CLI"), "{body}");
    assert!(body.contains("strike 1"), "{body}");
}

// --- freebuff_country_test.go ----------------------------------------------------------

// go: internal/proxy/executor/freebuff_country_test.go::TestFreebuffCountryRefusal_MatchesRegionCopyOnly
#[test]
fn go_freebuff_country_refusal_matches_region_copy_only() {
    for (body, want) in [
        (r#"{"status":"country_blocked"}"#, true),
        (r#"{"countryBlockReason":"country_not_allowed"}"#, true),
        (
            r#"{"message":"This model is not available in your country"}"#,
            true,
        ),
        (r#"{"error":"Authentication failed"}"#, false),
        (r#"{"status":"model_locked","currentModel":"a/b"}"#, false),
    ] {
        assert_eq!(country_refusal(body.as_bytes()), want, "{body}");
    }
}

// go: internal/proxy/executor/freebuff_country_test.go::TestRequestFreebuffSession_CountryRefusalBecomesAStructuredError
#[tokio::test]
async fn go_request_freebuff_session_country_refusal_becomes_a_structured_error() {
    let _serial = serial().await;
    let base = spawn_mock(|_| MockResp::json(403, r#"{"status":"country_blocked","countryCode":"ID","countryBlockReason":"country_not_allowed"}"#)).await;
    let error = request_session(
        None,
        &client(),
        &base,
        "tok-country",
        "deepseek/deepseek-v4-flash",
        &[],
    )
    .await
    .expect_err("country refusal must fail admission");
    let FbError::Upstream { status, body } = error else {
        panic!("expected an upstream error")
    };
    assert_eq!(status, 403);
    let body = String::from_utf8_lossy(&body);
    assert!(body.contains("country_blocked"), "{body}");
    assert!(body.contains("ID"), "{body}");
}

// go: internal/proxy/executor/freebuff_country_test.go::TestRequestFreebuffSession_AdmittedSessionInABlockedRegionStillWorks
#[tokio::test]
async fn go_request_freebuff_session_admitted_session_in_a_blocked_region_still_works() {
    let _serial = serial().await;
    let base = spawn_mock(|_| {
        MockResp::json(
            200,
            r#"{
        "status": "active",
        "accessTier": "limited",
        "instanceId": "inst-blocked",
        "model": "deepseek/deepseek-v4-flash",
        "expiresAt": "2030-01-01T00:00:00Z",
        "countryCode": "ID",
        "countryBlockReason": "country_not_allowed"
    }"#,
        )
    })
    .await;
    let session = request_session(
        None,
        &client(),
        &base,
        "tok-blocked",
        "deepseek/deepseek-v4-flash",
        &[],
    )
    .await
    .expect("the session is admitted");
    assert_eq!(session.instance_id, "inst-blocked");
}

// --- freebuff_lease_test.go -----------------------------------------------------------------

fn admission_counter(
    prefix: &'static str,
) -> (
    Arc<AtomicUsize>,
    impl Fn(MockReq) -> MockResp + Send + Sync + 'static,
) {
    let posts = Arc::new(AtomicUsize::new(0));
    let hits = posts.clone();
    (posts, move |req: MockReq| {
        if req.path != ADMISSION_PATH {
            return MockResp::json(404, "{}");
        }
        let n = hits.fetch_add(1, Ordering::SeqCst);
        let letter = (b'A' + n as u8) as char;
        MockResp::json(
            200,
            &format!(
                r#"{{"status":"active","instanceId":"{prefix}{letter}","expiresAt":"2099-01-01T00:00:00Z"}}"#
            ),
        )
    })
}

// go: internal/proxy/executor/freebuff_lease_test.go::TestFreebuffLease_TwoClaimersConverge
#[tokio::test]
async fn go_freebuff_lease_two_claimers_converge() {
    let _serial = serial().await;
    let (posts, handler) = admission_counter("inst-");
    let base = spawn_mock(handler).await;
    let store = Arc::new(MemLeaseStore::default());
    let (token, model) = ("tok-converge", "m-converge");
    clear_session(token, model);
    let claim = |store: Arc<dyn LeaseStore>, base: String| async move {
        request_session(Some(&store), &client(), &base, token, model, &[]).await
    };
    let (first, second) = tokio::join!(
        claim(dyn_store(&store), base.clone()),
        claim(dyn_store(&store), base.clone())
    );
    let (first, second) = (first.unwrap(), second.unwrap());
    assert_eq!(first.instance_id, second.instance_id, "claimers diverged");
    assert_eq!(posts.load(Ordering::SeqCst), 1, "exactly one upstream POST");
}

// go: internal/proxy/executor/freebuff_lease_test.go::TestFreebuffLease_FollowerReadsNoPost
#[tokio::test]
async fn go_freebuff_lease_follower_reads_no_post() {
    let _serial = serial().await;
    let posts = Arc::new(AtomicUsize::new(0));
    let hits = posts.clone();
    let base = spawn_mock(move |req| {
        if req.path != ADMISSION_PATH {
            return MockResp::json(404, "{}");
        }
        hits.fetch_add(1, Ordering::SeqCst);
        MockResp::json(
            200,
            r#"{"status":"active","instanceId":"inst-sib","expiresAt":"2099-01-01T00:00:00Z"}"#,
        )
    })
    .await;
    let store = dyn_store(&Arc::new(MemLeaseStore::default()));
    let (token, model) = ("tok-follow", "m-follow");
    clear_session(token, model);
    let sibling = request_session(Some(&store), &client(), &base, token, model, &[])
        .await
        .unwrap();
    assert_eq!(sibling.instance_id, "inst-sib");
    // Evict memory only: the lookup must now be served from the lease (L2).
    clear_session(token, model);
    let followed = get_session(Some(&store), token, model)
        .await
        .expect("lease hit");
    assert_eq!(followed.instance_id, "inst-sib");
    assert_eq!(posts.load(Ordering::SeqCst), 1, "a follower must not POST");
}

// go: internal/proxy/executor/freebuff_lease_test.go::TestFreebuffLease_DropIsCompareAndDelete
#[tokio::test]
async fn go_freebuff_lease_drop_is_compare_and_delete() {
    let store = Arc::new(MemLeaseStore::default());
    let dynamic = dyn_store(&store);
    let (token, model) = ("tok-drop", "m-drop");
    let key = session_lease_key(token, model);
    let hour = Duration::from_secs(3600);
    dynamic
        .acquire_lease(LEASE_SCOPE_FREEBUFF_SESSION, &key, "inst-old", hour)
        .await
        .unwrap();
    dynamic
        .release_lease(LEASE_SCOPE_FREEBUFF_SESSION, &key, "inst-old")
        .await
        .unwrap();
    dynamic
        .acquire_lease(LEASE_SCOPE_FREEBUFF_SESSION, &key, "inst-new", hour)
        .await
        .unwrap();
    // A stale holder dropping with its old id is a no-op.
    drop_lease(Some(&dynamic), token, model, "inst-old").await;
    let lease = dynamic
        .read_lease(LEASE_SCOPE_FREEBUFF_SESSION, &key)
        .await
        .unwrap()
        .expect("fresh row survives");
    assert_eq!(lease.value, "inst-new");
}

// go: internal/proxy/executor/freebuff_lease_test.go::TestFreebuffLease_NilStoreUnchanged
#[tokio::test]
async fn go_freebuff_lease_nil_store_unchanged() {
    let _serial = serial().await;
    let posts = Arc::new(AtomicUsize::new(0));
    let hits = posts.clone();
    let base = spawn_mock(move |_| {
        hits.fetch_add(1, Ordering::SeqCst);
        MockResp::json(200, ACTIVE_SESSION)
    })
    .await;
    let (token, model) = ("tok-nil", "m-nil");
    clear_session(token, model);
    let session = request_session(None, &client(), &base, token, model, &[])
        .await
        .unwrap();
    assert_eq!(session.instance_id, "inst-x");
    assert_eq!(posts.load(Ordering::SeqCst), 1);
}

/// `LeaseStore` over the real SQLite `upstream_leases` table.
struct SqliteLeaseStore(busbar_db::Db);

#[async_trait]
impl LeaseStore for SqliteLeaseStore {
    async fn read_lease(&self, scope: &str, key: &str) -> Result<Option<crate::lease::Lease>> {
        Ok(
            busbar_db::settings::read_lease(&self.0, scope, key)?.map(|lease| crate::lease::Lease {
                scope: lease.scope,
                key: lease.key,
                value: lease.value,
                expires_at: lease.expires_at.into(),
            }),
        )
    }
    async fn acquire_lease(
        &self,
        scope: &str,
        key: &str,
        value: &str,
        ttl: Duration,
    ) -> Result<bool> {
        busbar_db::settings::acquire_lease(&self.0, scope, key, value, ttl)
    }
    async fn release_lease(&self, scope: &str, key: &str, value: &str) -> Result<()> {
        busbar_db::settings::release_lease(&self.0, scope, key, value)
    }
}

// go: internal/proxy/executor/freebuff_lease_test.go::TestFreebuffLease_SQLiteConverge
#[tokio::test]
async fn go_freebuff_lease_sqlite_converge() {
    let _serial = serial().await;
    let dir = tempfile::tempdir().unwrap();
    let db = busbar_db::Db::open(dir.path().join("leases.sqlite")).unwrap();
    busbar_db::schema::ensure_upstream_leases(&db).unwrap();
    let (first, second): (Arc<dyn LeaseStore>, Arc<dyn LeaseStore>) = (
        Arc::new(SqliteLeaseStore(db.clone())),
        Arc::new(SqliteLeaseStore(db)),
    );
    let (posts, handler) = admission_counter("sql-");
    let base = spawn_mock(handler).await;
    let (token, model) = ("tok-sql", "m-sql");
    clear_session(token, model);
    let http = client();
    let (a, b) = tokio::join!(
        request_session(Some(&first), &http, &base, token, model, &[]),
        request_session(Some(&second), &http, &base, token, model, &[]),
    );
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_eq!(a.instance_id, b.instance_id, "diverged on sqlite");
    assert_eq!(posts.load(Ordering::SeqCst), 1);
}

// go: internal/proxy/executor/freebuff_lease_test.go::TestForwardFreebuff_UsesLeaseStore
#[tokio::test]
async fn go_forward_freebuff_uses_lease_store() {
    let _serial = serial().await;
    let posts = Arc::new(AtomicUsize::new(0));
    let hits = posts.clone();
    let base = spawn_mock(move |req| {
        if req.path == ADMISSION_PATH {
            hits.fetch_add(1, Ordering::SeqCst);
            return MockResp::json(
                200,
                r#"{"status":"active","instanceId":"inst-ls","expiresAt":"2099-01-01T00:00:00Z"}"#,
            );
        }
        if req.path == RUN_PATH {
            return MockResp::json(200, r#"{"runId":"run-ls"}"#);
        }
        if req.path.ends_with("/chat/completions") {
            return MockResp::json(200, CHAT_OK);
        }
        MockResp::json(404, "{}")
    })
    .await;
    let store = Arc::new(MemLeaseStore::default());
    let executor = FreebuffExecutor {
        leases: Some(dyn_store(&store)),
    };
    let (token, model) = ("tok-fwls", "m-fwls");
    clear_session(token, model);
    let body = json!({"model": model, "messages": [{"role": "user", "content": "hi"}]});
    executor
        .execute(exec_request(&base, token, body.clone()))
        .await
        .unwrap();
    // A cold memory cache must follow the lease instead of POSTing again.
    clear_session(token, model);
    executor
        .execute(exec_request(&base, token, body))
        .await
        .unwrap();
    assert_eq!(posts.load(Ordering::SeqCst), 1);
}

// --- freebuff_switch_test.go --------------------------------------------------------------------

// go: internal/proxy/executor/freebuff_switch_test.go::TestSwitchFreebuffModel_ReleasesHeldSessionThenAdmitsNewModel
#[tokio::test]
async fn go_switch_freebuff_model_releases_held_session_then_admits_new_model() {
    let _serial = serial().await;
    set_session(
        "tok",
        "model-a",
        Session {
            instance_id: "i-old".into(),
            expires_at: SystemTime::now() + Duration::from_secs(3600),
        },
    );
    let seen = Arc::new(PlMutex::new((
        Vec::<&'static str>::new(),
        String::new(),
        String::new(),
    )));
    let log = seen.clone();
    let base = spawn_mock(move |req| {
        let release = req.method == "DELETE" && req.path == format!("{SESSION_PATH}{ATTEMPT_RELEASE_SUFFIX}");
        let admit = req.method == "POST" && req.path == ADMISSION_PATH;
        let mut log = log.lock();
        if release {
            log.0.push("DELETE");
            log.1 = header(&req.headers, INSTANCE_HEADER);
            return MockResp::json(200, r#"{"status":"ended","freebucksRefund":3}"#);
        }
        if admit {
            log.0.push("POST");
            log.2 = header(&req.headers, "x-freebuff-model");
            return MockResp::json(200, r#"{"status":"active","instanceId":"i-new","currentModel":"model-b","expiresAt":"2030-01-01T00:00:00Z"}"#);
        }
        MockResp::json(404, "{}")
    })
    .await;
    let result = switch_model(None, &client(), &base, "tok", "i-old", "model-b", &[])
        .await
        .unwrap();
    let (methods, instance, model) = {
        let seen = seen.lock();
        (seen.0.clone(), seen.1.clone(), seen.2.clone())
    };
    assert_eq!(
        methods,
        ["DELETE", "POST"],
        "release must land before the admission POST"
    );
    assert_eq!(instance, "i-old");
    assert_eq!(model, "model-b");
    assert_eq!(
        (result.instance_id.as_str(), result.model.as_str()),
        ("i-new", "model-b")
    );
    assert_eq!(result.freebucks_refund, 3);
    assert!(
        get_session(None, "tok", "model-a").await.is_none(),
        "released seat must be evicted"
    );
    assert_eq!(
        get_session(None, "tok", "model-b")
            .await
            .map(|s| s.instance_id),
        Some("i-new".to_owned())
    );
}

// go: internal/proxy/executor/freebuff_switch_test.go::TestReleaseFreebuffSession_MissingRowIsNotAnError
#[tokio::test]
async fn go_release_freebuff_session_missing_row_is_not_an_error() {
    let base = spawn_mock(|_| MockResp::json(404, "{}")).await;
    let refund = release_session(&client(), &base, "tok", "i-gone", &[])
        .await
        .expect("a missing row is tolerated");
    assert_eq!(refund, 0);
}

// go: internal/proxy/executor/freebuff_switch_test.go::TestReleaseFreebuffSession_RequiresInstanceID
#[tokio::test]
async fn go_release_freebuff_session_requires_instance_id() {
    assert!(
        release_session(&client(), "https://example.invalid", "tok", "", &[])
            .await
            .is_err()
    );
}

// --- freebuff_parity_test.go ------------------------------------------------------------------

// go: internal/proxy/executor/freebuff_parity_test.go::TestFreebuff_IdentityHeaders
#[test]
fn go_freebuff_identity_headers() {
    let mut headers = HeaderMap::new();
    apply_identity_headers(&mut headers);
    assert_eq!(header(&headers, CLIENT_VERSION_HEADER), CLI_VERSION);
    assert_eq!(header(&headers, CLIENT_HEADER), CLIENT_HEADER_VALUE);
    let env = header(&headers, ENV_HEADER);
    assert!(env.starts_with("v1;"), "{env}");
    for key in ["in=", "out=", "tp=", "term=", "sz=", "ci=", "px=", "tls="] {
        assert!(env.contains(key), "{ENV_HEADER} is missing {key}: {env}");
    }
}

// go: internal/proxy/executor/freebuff_parity_test.go::TestFreebuff_ClientIDIsPerRun
#[test]
fn go_freebuff_client_id_is_per_run() {
    let (first, second) = (client_id(), client_id());
    assert!(!first.is_empty());
    assert_ne!(first, second);
    assert!(!first.starts_with("9router-"));
}

// go: internal/proxy/executor/freebuff_parity_test.go::TestFreebuff_AgentIDPrefersCatalog
#[tokio::test]
async fn go_freebuff_agent_id_prefers_catalog() {
    let _serial = serial().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let hits = calls.clone();
    let base = spawn_mock(move |req| {
        if req.path != CATALOG_PATH {
            return MockResp::json(404, "{}");
        }
        hits.fetch_add(1, Ordering::SeqCst);
        assert_eq!(header(&req.headers, CATALOG_PROTOCOL_HEADER), "1");
        MockResp::json(
            200,
            r#"{"rows":[{"key":"deepseek/deepseek-v4-flash","handle":"base3-free-from-catalog"}]}"#,
        )
    })
    .await;
    let agent = agent_id_for_model(&client(), &base, "tok", "deepseek/deepseek-v4-flash").await;
    assert_eq!(agent, "base3-free-from-catalog");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let cached = agent_id_for_model(&client(), &base, "tok", "deepseek/deepseek-v4-flash").await;
    assert_eq!(cached, "base3-free-from-catalog");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "catalog must be cached after the first fetch"
    );
}

// go: internal/proxy/executor/freebuff_parity_test.go::TestFreebuff_AgentIDFallsBackToTable
#[tokio::test]
async fn go_freebuff_agent_id_falls_back_to_table() {
    let _serial = serial().await;
    let base = spawn_mock(|_| MockResp::json(500, "nope")).await;
    let agent = agent_id_for_model(&client(), &base, "tok", "z-ai/glm-5.2").await;
    assert_eq!(agent, "base3-free-glm");
}

// go: internal/proxy/executor/freebuff_parity_test.go::TestFreebuff_FinishRunCarriesAccounting
#[tokio::test]
async fn go_freebuff_finish_run_carries_accounting() {
    let captured = Arc::new(PlMutex::new(Value::Null));
    let slot = captured.clone();
    let base = spawn_mock(move |req| {
        *slot.lock() = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
        MockResp::json(200, "{}")
    })
    .await;
    finish_run(&client(), &base, "tok", "run-1", "completed").await;
    let body = captured.lock();
    for key in [
        "action",
        "runId",
        "status",
        "totalSteps",
        "directCredits",
        "totalCredits",
        "steps",
    ] {
        assert!(
            body.get(key).is_some(),
            "finish body is missing {key}: {body}"
        );
    }
    assert_eq!(body["action"], "FINISH");
}

// --- freebuff_relay_test.go ---------------------------------------------------------------------

// go: internal/proxy/executor/freebuff_relay_test.go::TestFreebuffRelay_UnrelayedConnectionSendsNoRelayHeaders
#[tokio::test]
async fn go_freebuff_relay_unrelayed_connection_sends_no_relay_headers() {
    let seen = Arc::new(PlMutex::new((String::new(), String::new())));
    let log = seen.clone();
    let base = spawn_mock(move |req| {
        *log.lock() = (
            header(&req.headers, "x-relay-target"),
            header(&req.headers, "x-relay-path"),
        );
        MockResp::json(200, r#"{"status":"active","instanceId":"inst-1"}"#)
    })
    .await;
    post_session(&client(), &base, "tok", "m-1", &[])
        .await
        .unwrap();
    assert_eq!(*seen.lock(), (String::new(), String::new()));
}

// --- freebuff_wire_test.go -------------------------------------------------------------------------

// go: internal/proxy/executor/freebuff_wire_test.go::TestForwardFreebuff_WireShapeMatchesCLI
#[tokio::test]
async fn go_forward_freebuff_wire_shape_matches_cli() {
    let _serial = serial().await;
    struct Capture {
        path: String,
        headers: HeaderMap,
        body: String,
    }
    let seen = Arc::new(PlMutex::new(Vec::<Capture>::new()));
    let log = seen.clone();
    let base = spawn_mock(move |req| {
        let body = String::from_utf8_lossy(&req.body).into_owned();
        log.lock().push(Capture { path: req.path.clone(), headers: req.headers.clone(), body: body.clone() });
        if req.path == CATALOG_PATH {
            return MockResp::json(200, r#"{"rows":[{"key":"deepseek/deepseek-v4-flash","handle":"base3-free-from-catalog"}]}"#);
        }
        if req.path == ADMISSION_PATH {
            return MockResp::json(200, r#"{"status":"active","instanceId":"cli:inst-1","expiresAt":"2030-01-01T00:00:00Z"}"#);
        }
        if req.path == RUN_PATH {
            return if body.contains("\"START\"") {
                MockResp::json(200, r#"{"runId":"run-1"}"#)
            } else {
                MockResp::json(200, "{}")
            };
        }
        if req.path.ends_with("/chat/completions") {
            return MockResp::json(200, CHAT_OK);
        }
        MockResp::json(404, "{}")
    })
    .await;
    let token = "tok-wire";
    clear_session(token, "deepseek/deepseek-v4-flash");
    let mut request = exec_request(
        &base,
        token,
        json!({"model":"deepseek/deepseek-v4-flash","messages":[{"role":"user","content":"hi"}],"tools":[{"type":"function","function":{"name":"bash"}}]}),
    );
    request.upstream.headers = vec![("User-Agent".into(), CHAT_USER_AGENT.into())];
    FreebuffExecutor { leases: None }
        .execute(request)
        .await
        .unwrap();

    let seen = seen.lock();
    let chat = seen
        .iter()
        .find(|c| c.path.ends_with("/chat/completions"))
        .expect("no chat request");
    let agent_run = seen
        .iter()
        .find(|c| c.path == RUN_PATH && c.body.contains("\"START\""))
        .expect("no agent-run start");
    let admission = seen
        .iter()
        .find(|c| c.path == ADMISSION_PATH)
        .expect("no admission");
    assert_eq!(header(&chat.headers, CLIENT_HEADER), "cli");
    assert_eq!(header(&chat.headers, CLIENT_VERSION_HEADER), "0.2.38");
    assert!(header(&chat.headers, ENV_HEADER).starts_with("v1;"));
    assert_eq!(header(&chat.headers, "user-agent"), CHAT_USER_AGENT);
    assert_eq!(header(&chat.headers, "x-freebuff-sse-gzip-recovery"), "1");
    assert_eq!(header(&admission.headers, CLIENT_HEADER), "cli");
    assert!(
        agent_run.body.contains("base3-free-from-catalog"),
        "{}",
        agent_run.body
    );
    assert!(
        !chat.body.contains("\"codebuff_metadata\":\""),
        "metadata must not sit at the body root"
    );
    assert!(
        chat.body.contains("\"codebuff\":{\"codebuff_metadata\":{"),
        "{}",
        chat.body
    );
    for needle in [
        "\"freebuff_instance_id\":\"cli:inst-1\"",
        "\"surface\":\"cli\"",
        "\"allow_fallbacks\":false",
        "\"cost_mode\":\"free\"",
        "\"freebuff_client_env\":\"v1;",
    ] {
        assert!(
            chat.body.contains(needle),
            "body is missing {needle}: {}",
            chat.body
        );
    }
}
